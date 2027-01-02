# Measuring and scaling Munarium performance

Measure Munarium as an application pipeline, not as one requests-per-second
number. Uploading bytes, making a corpus searchable, retrieving useful evidence
and producing a verified model answer have different costs and completion
conditions. A faster response is not an improvement if it silently omits documents,
returns poorer evidence or consumes more provider budget than the application allows.

This guide describes the implemented Server paths and telemetry, how to design
repeatable experiments, and where additional capacity or engineering work can
help. It is based on the current repository code and published Server deployment
architecture. Example capacities are planning illustrations, not benchmark results
or promised limits. See [Observability](../observability.md) for the broader
operational/evidence model and [Datastore](datastore.md) for artifact deployment.

## 1. Define the result you want to improve

Use a scorecard with these independent outcomes. Set targets before running the
experiment, including the acceptable error rate and minimum evidence quality.

| Workload | Completion condition | Primary measurements |
|---|---|---|
| Ingestion | Intended documents and bytes are durably stored and correctly bound | Newly stored documents/s, source MiB/s, errors, retries, duplicates, transfer latency |
| Index construction | Intended sources extracted, chunks indexed and verification accepted | Sources/s, chunks/s, build wall time, failed/empty extraction, disk/WAL growth |
| Publication | Approved logical version and artifact are available on serving replicas | Queue wait, verification/promotion time, hydration time, time until searchable |
| Retrieval | Relevant evidence returned from intended collections and pinned indexes | Successful queries/s, p50/p95/p99, recall/ranking, skipped collections, time to first evidence |
| AI query | Complete, policy-compliant answer delivered and recorded | End-to-end latency, successful answers/s, tokens/answer, retries, verification failures, provider cost |
| Mixed traffic | Foreground targets hold while ingestion, indexing and reporting continue | Tail latency, goodput, overload, pool/CPU/disk saturation, backlog growth |

**Goodput** means successful, useful work per second. Keep offered, admitted,
completed, failed, cancelled and timed-out work separate. A batch returning 200
with per-file errors is not a completely successful batch. A run awaiting human
approval has not finished publishing. An AI turn with missing evidence has not
passed merely because the HTTP status is 200.

Measure ingestion-to-searchable latency from document arrival through extraction,
index construction, verification, approval and serving readiness. Report human
approval time separately from machine processing time. Similarly distinguish a
queued build's submission latency from queue wait and execution duration.

## 2. Where time and capacity go

```mermaid
flowchart TD
    A[Client and load generator] --> G[Gateway or load balancer]
    G --> S[Server replica: REST or gRPC admission]
    S --> I[Ingest and source binding]
    I --> O[Source bytes: PostgreSQL or object storage]
    S --> B[Runbook execution and index construction]
    B --> P[Shared PostgreSQL: metadata, chunks, ledger, jobs]
    B --> D[Datastore artifacts: durable L2]
    D --> L[Per-replica L1 disk and L0 open shards]
    S --> R[Collection selection and bounded retrieval]
    R --> P
    R --> L
    R --> E[Optional Matrix and other evidence layers]
    R --> M[Optional model calls and verification]
    M --> V[External AI provider]
    S --> Q[Bounded interaction writer]
    Q --> P
```

REST and gRPC are two request planes in the same process. Their admission limits
are separate, but they share CPU, memory, PostgreSQL pools and downstream
resources. Datastore is an engine/cache path inside the Server, with optional
separate builder processes; it is not a replacement for PostgreSQL or an
automatically managed standalone retrieval fleet.

PostgreSQL stores the shared state that makes multiple replicas cooperate:
ledger sequencing, idempotency records, registry documents, sessions, runbooks,
artifact catalogs, bindings, build jobs and rollout decisions. Source bytes must
also be shared across replicas. Cloud artifact storage supplies durable L2 while
each replica hydrates its own L1 and opens its own L0 shards.

That architecture supports scale-out, but not unlimited linear scaling. Requests
can still contend on one database, one collection's indexes, one ledger lineage,
one session, storage bandwidth or a provider quota. Measure those shared resources
before deciding that another Server replica is the right intervention.

## 3. What Munarium measures and records today

### Process metrics: live, per replica

The operations listener exposes unauthenticated Prometheus text at `/metrics`,
normally on port 9090. Keep it on an internal monitoring network; for a local
Docker experiment, add this port to the existing Server service and recreate it:

```yaml
services:
  server:
    ports:
      - "127.0.0.1:19090:9090"
```

Do not replace existing REST/gRPC mappings when merging the fragment. A scraper
running in another container can instead use the Server's internal service name
and port 9090. Give **every replica its own scrape target**, rather than scraping
one load-balanced address and treating its alternating counters as one process.

The fixed registry in [metrics.rs](../../src/munarium-server/src/metrics.rs) emits:

| Metric or family | What it measures | Interpretation |
|---|---|---|
| `munarium_build_info` | Build metadata | Record with the image digest and deployment revision |
| `munarium_process_info` | A name for the process, new after each start | A changed value means that the counters start at zero again |
| `munarium_http_requests_total` | Request outcomes by plane, route template, method and status class | Includes the gRPC plane under the same family; inspect plane/status mapping |
| `munarium_http_request_duration_seconds` | Request duration histogram by plane and route | No success-only label; failures/refusals affect the distribution |
| `munarium_db_pool_connections`, `munarium_db_pool_idle` | Open/idle SQLx connections | Busy connections are their difference, not a pool-wait measurement |
| `munarium_db_pool_requests_total`, `munarium_db_pool_waits_total`, `munarium_db_pool_wait_seconds_total` | Explicit checkouts, pending checkouts that saw a full pool with no idle connection, and cumulative seconds from the first pending poll until completion or cancellation | PostgreSQL only. Covers quotas, evidence totals and the run lock. Includes SQLx validation after waiting. Excludes implicit statement and transaction checkouts. The saturation check is a snapshot and may race other callers. |
| `munarium_claims_checked` | 1 after Server has found that all stored claims can be read, else 0 | While it is 0, [fact reads with a limit or a scope](../api/rest.md#time-of-a-fact-read) take the time of a full read. Server looks every ten minutes. |
| `munarium_claim_parts` | Number of parts of the table of claims, 0 while it is not divided | While it is 0, everything works as before. The log gives [the reason](server-1.7.md#claims-in-parts). |
| `munarium_session_ranges_ready` | 1 while the turns of sessions are in ranges and the next range exists, else 0 | While it is 0, sessions and turns work as before. The log gives [the reason](server-1.7.md#session-turns-in-ranges). Server looks every ten minutes. |
| `munarium_gate_reads_total` | Reads of a lineage for the checks of an append by `read`: `whole`, `keyed`, or both with an `equal` or a `different` result | See `MUNARIUM_GATE_READS`. A log line names the version of each difference. |
| `munarium_admission_requests_total`, `munarium_admission_waits_total`, `munarium_admission_wait_seconds_total` | Permit attempts, waits and cumulative pending seconds by `queue` (`inference` or `evidence`) | Includes waits that time out. Immediate grants add no time. HTTP and gRPC slot checks shed excess work immediately. |
| `munarium_direct_build_memory_wait_seconds_total` | Cumulative seconds from a direct builder's first failed reservation until grant or withdrawal | Includes time between attempts. Compare with `munarium_direct_build_memory_waits_total`. An immediate grant adds no time. |
| `munarium_cache_entries`, `munarium_cache_bytes` | Current entry counts and known resident payload bytes by `cache` | Every cache reports both. The bytes of `l0` are what open Datastore indexes keep in memory, without mapped files. Datastore tiers are absent when inactive. A busy embedding map can omit its count. Sizes exclude allocator overhead and evicted entries still held by readers. |
| `munarium_db_pool_max_connections` | The pool for requests, set or chosen at startup | Compare busy connections with it; the sum across pods is the database budget |
| `munarium_replica_count` | Configured `MUNARIUM_REPLICA_COUNT` | Compare with the number of live scrape targets; the Server does not observe membership |
| `munarium_index_build_jobs{state}`, `munarium_index_build_oldest_pending_seconds`, `munarium_index_build_queue_up` | Open durable build jobs (all tenants) and oldest pending age, read per scrape | Every replica reports the same shared queue, so take the max, not the sum. `up` 0 means the read failed or exceeded 2 s, and the counts are absent |
| `munarium_interactions_queue_depth` | Pending audit records | A sustained rise signals the writer is falling behind |
| `munarium_interactions_dropped_total` | Full or closed queue, or writes unconfirmed at shutdown | Reports may undercount requests. Check the [shutdown log](../ops/clustering.md#how-to-run-it) for the final count |
| `munarium_interactions_insert_failures_total` | Failed audit inserts | Different from queue overflow; inspect database failures |
| `munarium_load_shed_total` | Admission refusals under concurrency pressure | A capacity signal, not evidence that rejected work completed quickly |
| `munarium_admission_total`, `munarium_admission_shed_total` | Admissions by plane, work class and slot (`ordinary`/`reserve`); sheds by plane and class ([admission classes](../ops/admission.md)) | Every shed is also in `munarium_load_shed_total`. Classes come from a fixed allowlist, so the series set is bounded |
| `munarium_admission_slots`, `munarium_admission_slots_in_use` | Configured and held slots per plane and pool (`ordinary`, plus `reserve` and `heavy` when enabled) | Polled at scrape time; a sample, not a peak |
| `munarium_provider_calls_total` | Instrumented completion/embedding operations, by provider/model/kind/outcome | Internal HTTP retries are not separate operations in this counter |
| `munarium_provider_call_duration_seconds` | Instrumented provider operation latency by provider/kind | Includes the adapter operation and its retries; not a per-model histogram |
| `munarium_provider_tokens_total` | Successful completion input/output tokens by provider/model | Not a complete billing ledger; embedding cache hits and embedding token billing are not counted here |
| `munarium_runbook_step_transitions_total` | Transitions by resulting state | Not a per-step duration histogram or completed-document counter |
| `munarium_index_build_total` | Derived-artifact build outcomes by mode/outcome | Not all ordinary PostgreSQL index builds or upload activity |
| `munarium_index_build_chunks_total`, `munarium_index_build_bytes_total` | Work sealed into derived artifacts | Counts artifact work, not original source bytes |
| `munarium_index_build_duration_seconds` | Derived-artifact phase duration: export, seal, publish, total | Phase timing does not include every upstream preparation step or queue wait |
| `munarium_pg_index_build_total`, `munarium_pg_index_build_duration_seconds` | Opt-in PostgreSQL collection and shape attempts, by kind and outcome, with exclusive phase durations and a total | Covers the builder call through readback |
| `munarium_pg_index_build_sources_total`, `munarium_pg_index_build_source_bytes_total` | Intended and reconciled sources, and source bytes read, by kind and build outcome | Bytes include reads on failed attempts and retries |
| `munarium_pg_index_build_goodput_chunks_total` | Newly committed chunks from complete PostgreSQL builds, by kind | Goodput here measures construction. Measure verification, approval and searchability separately |
| `munarium_pg_extraction_cache_total` | Extraction-cache events by bounded reason | Scope denials and hash mismatches are counted separately from hits and misses |
| `munarium_artifact_publication_blocked_total` | Builds whose result was a fleet-blocked artifact, by damage `mode` (`observe`/`enforce`) and `action` (`published`/`refused`) ([artifact damage](../ops/artifact-damage.md#builds-of-a-blocked-artifact)) | Counted only when damage handling is on; the artifact and incident ids are in the log, never in a label |
| `munarium_index_artifacts_waiting`, `munarium_index_artifacts_waiting_bytes` | Unused index artifacts and their bytes that [wait for their removal](datastore.md#removal-of-unused-index-files) | Counted by each replica every five minutes for the whole installation. Do not add the replicas |
| `munarium_index_artifacts_removed_total`, `munarium_index_artifact_removal_failures_total` | Artifacts whose files this replica removed, and attempts that failed | A failed one is tried again after 15 minutes |

Counters and histograms live in process memory and reset on restart. Gauges are
read from current state when rendered. Persist scrapes externally. Series may
not exist until an operation has occurred; an absent provider metric is not proof
of zero work on every possible model-calling path.

Routes use templates rather than object IDs. Metrics do not add tenant, user or
instance labels; the scraper supplies instance identity. Use reports for tenant
analysis and keep custom dashboard/model label variation controlled. Host CPU,
RSS, container throttling, filesystem utilization, network traffic and PostgreSQL
I/O statistics are **not** supplied by this registry; collect them from the
container/host/database monitoring system.

### Timing boundaries and histogram limits

Client-observed time includes connection setup/reuse, upload, gateway queues,
Server work, response delivery and client parsing. It is the acceptance measure
for an application user. Server timings help explain it; they are not substitutes.

For ordinary REST requests, the interaction's `latency_ms` is captured after the
handler returns and before response-body buffering finishes. The RED histogram
is observed after that buffering. Both start at middleware entry, so they include
request-body buffering but exclude earlier gateway/network delay. Large responses
can therefore make even these two Server measurements differ. Inspect
[middleware.rs](../../src/munarium-server/src/middleware.rs) when comparing planes.

SSE interaction/RED measurements are finalized at stream end, using the terminal
outcome rather than simply the opening HTTP 200. gRPC observes the completed
body/trailer outcome. Measure stream errors, disconnects and unfinished requests
at the client too: completed-request counters cannot describe all outstanding work
during an overload interval.

All built-in duration histograms use the same finite buckets: 5, 10, 25, 50, 100,
250 and 500 milliseconds, then 1, 2.5, 5, 10 and 30 seconds, plus `+Inf`.
This is adequate for many ordinary retrieval timings, but **does not resolve the
tail above 30 seconds**. A long index build or provider call may land entirely
in the overflow bucket. Retain raw client durations and run/job timestamps for
those workloads; do not report a histogram-derived 30-second p99 as a measured
upper bound. Counts and sums still include the longer observations.

### Persisted reports, interactions and execution records

Authenticated reports require the `mgmt` role. They read tenant-scoped shared
PostgreSQL records, so they aggregate activity across replicas:

| Surface | Useful measurements |
|---|---|
| `/v1/reports/timeseries?window=1h&plane=rest` | Request/error volume and stored latency p50/p95 over time |
| `/v1/reports/endpoints?window=1h&plane=rest` | Operation counts, errors, average and p95 latency |
| `/v1/reports/usage` | Usage grouped by supported user/session/runbook/collection dimensions |
| `/v1/reports/cost` | Completion tokens recorded on session turns, grouped by resolved provider/model |
| `/v1/reports/budgets` | Reserved/settled daily token use and remaining policy allowance |
| `/v1/reports/runbooks`, `/v1/reports/sessions`, `/v1/reports/evidence` | Workflow/session activity and evidence-layer outcomes/timing |
| `/v1/reports/audit` | Request IDs, identities, operation, status, latency and bounded request/response evidence |
| `/v1/runs/{run_id}` | Persisted execution and step state/details, including approval boundaries |
| `/v1/index-build-jobs/{job_id}` | Queue/worker state, attempts, result and error |
| `/admin/storage` | Datastore effective mode, capabilities, fleet/cache observations and shadow counters |

Time-series windows are `1h`, `24h`, `7d` and `30d`; use the
[REST/OpenAPI reference](../api/rest.md) for each report's filters. Usage, cost
and audit support explicit time bounds. Keep queries narrow during a load test:
report aggregation itself consumes the same PostgreSQL resources being measured.
Do not poll every dashboard page at high frequency as a substitute for scraping.

The interaction writer has a fixed 1024-record channel and one task per process,
inserting one row at a time. It does not block requests when the channel fills;
it drops records and increments a counter. Failed inserts are counted separately.
On the memory backend it logs/discards instead of persisting. The body capture
limit (`MUNARIUM_INTERACTION_BODY_MAX`, default 32768 bytes) controls stored body
detail, not the HTTP request-buffer limit or queue length. Larger/non-JSON bodies
are summarized with hashes and lengths, and designated secret responses are redacted.

Consequently, report counts are eventually visible and best-effort under pressure.
Wait for queue drain before a final report snapshot, and record dropped/failed
insert deltas. Do not treat stored reports as a complete denominator for overload,
authentication rejection or client timeout rates. Capture those at the client and
gateway and compare against process counters.

Session turns persist query, hits, envelopes, completion and hierarchy data.
Successful completion records aggregate the normal completion retries' token
counts. The cost report reads those session-turn records; it does not include
every direct provider request, failed/disconnected operation, embedding bill or
operator diagnostic. `/healthai` makes paid model calls through a separate probe
path and is not an ordinary readiness check. Reconcile usage with provider billing
before making dollar claims. See [Managing keys and secrets](managing-key-and-secrets.md).

## 4. Build a useful monitoring view

For local inspection, fetch the exposition without dumping configuration or keys:

```powershell
$metrics = (Invoke-WebRequest 'http://127.0.0.1:19090/metrics').Content
$metrics -split "`n" | Where-Object {
    $_ -match '^munarium_(http_requests_total|db_pool_|interactions_|load_shed_total)'
}
```

In Prometheus, select only the intended scrape job/environment. The examples
below assume you named that scrape job `munarium`. These expressions aggregate
replicas while preserving the route and plane where needed:

```promql
# Completed request rate, split by result class.
sum by (plane, status_class) (
  rate(munarium_http_requests_total{job="munarium"}[5m])
)

# Estimated fleet p95 by route; aggregate buckets before taking the quantile.
histogram_quantile(0.95,
  sum by (le, plane, route) (
    rate(munarium_http_request_duration_seconds_bucket{job="munarium"}[5m])
  )
)

# Request rate exceeding the last finite bucket, by route/plane.
sum by (plane, route) (
  rate(munarium_http_request_duration_seconds_count{job="munarium"}[5m])
)
-
sum by (plane, route) (
  rate(munarium_http_request_duration_seconds_bucket{job="munarium",le="30"}[5m])
)

# Audit loss and overload over the measurement window.
sum(increase(munarium_interactions_dropped_total{job="munarium"}[5m]))
sum(increase(munarium_interactions_insert_failures_total{job="munarium"}[5m]))
sum(increase(munarium_load_shed_total{job="munarium"}[5m]))
```

Run each expression separately. Use `rate`/`increase` to handle counter resets;
do not subtract arbitrary raw samples across a restart. Never average replica
p95s or combine p95s from different windows. Quantiles from buckets are estimates;
use raw observations for precise tail analysis. These are standard
[Prometheus histogram aggregation rules](https://prometheus.io/docs/practices/histograms/).

Alongside latency/throughput show admission refusals, audit loss, queue depth,
pool open/idle, PostgreSQL waits and connection count, container CPU/throttling,
RSS, disk free space, disk latency, network transfer and provider outcomes/tokens.
Add backlog age/count from build jobs and source/index completeness from the
application. A single green latency chart cannot reveal whether work is being
dropped or accepted faster than it can be indexed.

Use structured logs (`MUNARIUM_LOG_FORMAT=json`, with an appropriate `RUST_LOG`
filter) and record `x-munarium-request-id` at the client. Correlate slow/failing
samples with audit rows, run IDs, collection/index versions and the correct
replica. Current tracing is not an end-to-end exported OpenTelemetry span tree;
your gateway/application instrumentation must supply its own outer timing.

For PostgreSQL, have the DBA observe connections, wait events, locks, I/O, WAL,
checkpoints and vacuum activity. Where installed, `pg_stat_statements` identifies
expensive normalized SQL by calls, total/mean execution time and rows. It requires
server configuration; it is not installed automatically by this guide. I/O timing
fields require the appropriate timing configuration. See
[PostgreSQL's statistics documentation](https://www.postgresql.org/docs/16/pgstatstatements.html).
Use query plans on representative staging data; `EXPLAIN ANALYZE` executes its
statement and should not casually be applied to production mutations.

## 5. Design a repeatable performance experiment

### Fix the workload and environment

Record the image digest/source revision, enabled engines, CPU/RAM and Docker/VM
limits, storage type and capacity, database version/extensions/settings, replica
count, connection/admission limits, region/network path, and monitoring overhead.
For a Windows workstation, include Docker Desktop's Linux VM resource allocation
and distinguish Windows bind mounts from Linux named-volume storage.

Version the corpus manifest, document counts/bytes/media types, extraction outcomes,
chunk counts/length distribution, collections and index versions. Record shape and
runbook versions, retrieval parameters, Datastore artifact bindings, model/provider
selection and completion policy. Changing chunking can increase chunks/s by making
smaller chunks while reducing useful document throughput; retain both measures.

Use representative small, median, large and difficult documents, including PDF/OCR
cases if the application uses them. For retrieval, include frequent and rare
terms, multi-collection questions, answerable/unanswerable queries, authorization
variants, pinned historical versions and realistic session histories. Keep an
independent quality key outside the indexed corpus, as in [Creating a lab](creating-a-lab.md).

### Separate experiments before mixing them

Run this sequence so each additional component has an attributable cost:

1. **Single-operation baseline:** one upload, one build, one retrieval, one turn.
   Confirm correct results and metric/report visibility before generating load.
2. **Ingest only:** store/bind known files; keep index construction out of this
   interval and count newly stored bytes separately from duplicate skips.
3. **Index only:** build from an already stored corpus; measure extraction,
   database maintenance, artifact publication and activation separately.
4. **Retrieval only:** `complete: false`, with model-based query expansion disabled
   in the runbook as well. Disabling completion alone need not eliminate all model
   calls. Compare PostgreSQL, mirror, shadow and Datastore deliberately.
5. **AI completion:** use the same evidence workload with a pinned provider/model,
   context size, output ceiling and retry/verification policy. Measure actual calls
   and spend; a local stub is useful for load isolation but not a provider benchmark.
6. **Mixed traffic and recovery:** sustained foreground queries during ingest,
   index work, report reads, a rolling restart and artifact hydration.

Repeat with warm and cold conditions explicitly named. Distinguish a cold Server
process, empty L0, empty L1, database buffer-cache state and upstream provider
cache behavior. Recreating a container does not necessarily cold-start its named
volume, the operating-system page cache or PostgreSQL. Never drop production
caches or delete artifacts to manufacture a cold benchmark.

### Increase load without hiding overload

Use bounded client concurrency first to locate bottlenecks, then a scheduled
arrival-rate test to confirm the desired offered rate under load. A closed-loop
client waits for each result before offering more work, so it slows down when
the Server slows down and can conceal queueing pressure. An arrival-rate tool
such as k6 can separate arrivals from response time; record scheduled versus
started work and dropped iterations too. See the
[k6 open/closed workload model](https://grafana.com/docs/k6/latest/using-k6/scenarios/concepts/open-vs-closed/).

At each load step, wait for stabilization, then collect a steady-state interval
long enough to include checkpoints, cache churn, report writes and provider rate
windows relevant to that test. Repeat runs and publish sample counts, not just a
p99. A few dozen observations cannot establish a stable production tail. Retain
timeouts/cancellations as outcomes rather than deleting them from the dataset.

Measure from a generator with spare CPU/network capacity, ideally on another
machine for deployment benchmarks. Record connection reuse, TLS, request/response
sizes, retries and client timeouts. Keep one user's turns sequential within a
session; use many sessions/users for concurrent conversations. A shared-session
stress test is a separate contention experiment, not a typical traffic model.

Use stop conditions: excessive error rate, falling quality, audit loss, disk
headroom, growing backlog, unacceptable database waits or the model budget.
Report the highest **sustained** load that meets all targets, with operational
headroom, rather than the largest instantaneous burst accepted before collapse.

## 6. Large-scale ingestion and indexing

### Upload efficiently and measure the right bytes

Munarium provides single-file ingestion, batches and resumable manifest-based
bulk uploads. The bulk manifest supports up to 100,000 files, with at most 500
files per chunk. `mmctl bulk upload` defaults to 400 files and 140,000,000 raw
bytes per chunk, with `--chunk-files` and `--chunk-bytes` controls. These are
packaging limits, not server-side parallel worker counts. The current CLI sends
chunks sequentially; files within a submitted batch/chunk are processed in a loop.

Use manifest/status/complete to distinguish needed, stored, skipped-existing and
failed files, resume only outstanding work, and verify final hashes/bindings.
Manifest bookkeeping uses SQL groups of 5,000 rows; this is an implementation
batch size, not an environment setting. Raw upload throughput and per-document
processing efficiency must both be measured across realistic file sizes.

Document-carrying REST routes have a 256 MiB body ceiling; ordinary routes use
the smaller ordinary-body limit. JSON/base64 requests include approximately 4/3
encoding expansion plus JSON overhead, so a 256 MiB raw file does not fit in a
256 MiB JSON request. Request buffering, decoding and copies also consume memory.
Smaller bounded chunks can outperform very large requests when retries, competing
queries and memory pressure are included. See
[ingest_api.rs](../../src/munarium-server/src/ingest_api.rs) and
[body limits](../../src/munarium-server/src/rest.rs).

Start with a small number of independent upload streams and increase only while
useful byte throughput improves. Avoid simultaneous writes of different contents
to the same logical filenames. Measure source-store round trips, database binding
work and error/retry amplification before increasing frontend concurrency. For
large source collections, shared object storage can move document-byte traffic
off PostgreSQL; the database still owns metadata and coordination.

### Distinguish index construction paths

The ordinary collection-index path uses per-collection PostgreSQL partitions
with lexical GIN and vector HNSW indexes. It already batches chunk inserts in
groups of 200 with an array/`unnest` statement. It uses the local hash embedder
for this path; do not estimate its throughput as if every chunk called an AI
embedding API. Other provider-backed paths must be measured separately.

The ordinary build still performs source fetch, extraction, local embedding and
chunk insertion within a transaction spanning the collection build. Slow document
storage or OCR can therefore keep a connection/transaction occupied for a long
time. After building it performs partition maintenance with `VACUUM (ANALYZE)`;
measure through completion of maintenance and verification, not just the last
insert. Inspect [collections.rs](../../src/munarium-retrieval-pg/src/collections.rs).

The direct-build path deliberately extracts/prepares outside the insertion
transaction, then commits prepared chunks and builds the derived artifact from
the prepared work. It avoids the long extraction transaction, but accumulates
prepared chunks in memory. This exchanges one resource constraint for another;
measure peak RSS and the largest collection, and validate its logical identity,
embedding and artifact semantics before adopting it. See
[direct.rs](../../src/munarium-retrieval-pg/src/direct.rs) and the
[Datastore build workflow](datastore.md#5-backfill-and-verify-existing-indexes).

Normal runbook execution is ordered, with one executor per run protected by a
PostgreSQL advisory lock. `execution.order: collectionMajor` can reach a cutover
gate after each collection instead of building every collection before the first
gate under `stepMajor`. It changes request/approval boundaries; it does not
parallelize the build. Measure approval wall time separately and partition work
into operationally manageable collections without losing retrieval coverage.

Durable Datastore jobs decouple job submission from long execution. Each enabled
worker process runs one claimed job at a time and heartbeats its lease; multiple
worker processes can claim independent work. Add workers gradually while measuring
database connections, staging disk, source bandwidth and CPU. More workers do not
make one serialized collection build run in parallel, and queued jobs do not
automatically rewrite the ordinary runbook execution path.

Record at least: source bytes accepted, unique documents, extraction failures,
chunks committed, queue wait, extraction/build/maintenance wall times, sealed
artifact bytes, publication/verification time and first successful query against
the approved version.

### Measure PostgreSQL build phases and source coverage

Set `MUNARIUM_PG_INDEX_BUILD_METRICS=true` before starting Server to observe
collection, legacy shape, direct and semantic builds. The default is off.
The only labels are bounded build kinds, build outcomes, phases, source outcomes
and histogram buckets.
Server rejects any setting other than `true` or `false` at startup.

Each attempt partitions wall time from builder entry through return or future
drop. All five kinds use these eight phases.

| Phase | Work |
|---|---|
| `plan` | Scope and retention checks, source enumeration, recipe lookup and direct build spec |
| `fetch` | Source key preparation and byte reads |
| `extract` | Local extraction including queue or worker wait, plus document-intelligence escalation when used |
| `prepare` | Chunking, local embeddings and insert parameter preparation. Semantic builds also read pending chunks, pack batches and normalize vectors here. |
| `write` | Transaction setup, extraction records, provenance offset computation and records, and chunk inserts. Fenced direct builds also compute lexeme statistics in this transaction. Semantic vector batch writes include their individual commits. |
| `commit` | Chunk transaction commit |
| `maintenance` | Lexeme statistics computed outside the chunk transaction and `VACUUM (ANALYZE)` |
| `finish` | Watermark update, requested cutover and version readback. Semantic builds also read final vector coverage and update the binding. |

The additional phases distinguish source reuse, spool I/O, artifact publication
and model calls.

| Phase | Kinds | Work |
|---|---|---|
| `cache` | `direct`, `direct_spool`, `semantic` | Governed extraction-cache lookup, including hit validation. Cache population after a miss is part of `extract`. |
| `verify` | `direct`, `direct_spool`, `semantic` | Source-byte checks against the pinned snapshot under the build recipe. |
| `stage` | `direct`, `direct_spool`, `semantic` | Acquire the artifact attempt, including waits for earlier generations and fenced staged binding when reusing a verified artifact. Prepare and feed the Datastore writer. Spool builds also create the spool and encode and write its frames. |
| `spool_sync` | `direct_spool`, `semantic` | Flush the completed preparation spool to disk with `sync_data`. |
| `seal` | `direct`, `direct_spool`, `semantic` | Seal the Datastore artifact and write its local manifest. |
| `publish` | `direct`, `direct_spool`, `semantic` | Write publication intent when queued, upload and verify the new artifact, bind it, and settle the attempt. |
| `embed` | `semantic` | Await the embedding endpoint, including client-side metering and response handling inside the call. Local batch preparation and PostgreSQL writes have their own phases. |

A `semantic` job that keeps its passages
[only in parts](datastore.md#passages-only-in-the-parts-of-an-index) uses the
phases of `direct_spool`. Any other reports zero for them. Its `embed` phase then
covers all work on the parts until the last one is sealed.

Direct preparation runs outside the chunk transaction. During a spool join,
wall time follows the earliest active worker in snapshot order, with `fetch`
covering waits with no active worker. Foreground progress, chunking and staging
take precedence when they overlap worker activity. The resulting phase totals
describe elapsed build time across the workers. The semantic observation starts
after provider and recipe resolution and spans logical chunks, vector filling
and the final binding update.

Compare the sum of the reported phases with `phase="total"` for the same kind
and outcome. The registry rounds each observation down to microseconds.
Allow up to one microsecond per reported phase per attempt and compare after
sampling stops, since a scrape can overlap a record. For attempts above the
30-second bucket boundary, use raw durations from the opt-in Server debug log
event `PostgreSQL index build measured`. Measure request arrival, external
verification, approval and the first successful pinned query in the same
experiment for end-to-end acceptance.

In `munarium_pg_index_build_sources_total`, the `intended` count equals the
sum of all other source outcomes for the same kind and build outcome. A refusal
before enumeration has no observed source count. `indexed` means the source
contributed chunks in a committed transaction. Direct and semantic builds
count a source separately as `cache_hit` when its cached extraction contributed
newly committed chunks. A cache hit reads zero source-store bytes. `reused`
counts sources attributed to an existing logical version, including converged
direct builds and semantic resumes. `empty`, `failed` and `deferred` record
extraction or source processing outcomes. `cancelled`
counts a source interrupted by cancellation, `uncommitted` counts sources whose
prepared chunks did not reach a confirmed commit, and `not_attempted` counts
remaining enumerated sources after an interruption. An attempt can return an
index with a `partial`, `deferred` or `cancelled` outcome. Chunk goodput counts
only `completed` attempts, which commit chunks for every intended source and
return successfully. A direct attempt also needs a successful artifact outcome.
A fresh semantic attempt must reach full vector coverage. A resumed semantic
attempt can fill missing vectors without counting its existing chunks again.

For an overhead check, set `MUNARIUM_TEST_DATABASE_URL` to a disposable
PostgreSQL database and run the corresponding test from `server/`.

```console
cargo test -p munarium-server --lib pg_index_build_metrics_overhead -- --ignored --nocapture
cargo test -p munarium-server --lib pg_direct_index_build_metrics_overhead -- --ignored --nocapture
cargo test -p munarium-server --lib pg_semantic_index_build_metrics_overhead -- --ignored --nocapture
```

Each kind uses one warm-up pair and 20 measured pairs of fresh builds on 12
identical fictional inputs per arm. The test stages both inputs before timing,
alternates arm order and measures through observer recording. The predeclared
limit on median paired overhead is the greater of 1 ms and 5% of median baseline
time. The direct trial covers memory preparation, a two-worker spool with
bounded seal and a primed extraction cache. The semantic trial uses the loopback
embedding stub with real PostgreSQL vector writes. Repeat on the target hardware
with a representative corpus before using the result for release qualification.

The 4 December 2026 local trial used Windows 11, an Intel Core i7-10750H,
and PostgreSQL 16.15 with pgvector 0.8.6. The semantic arms reused their
connection pools across pairs and used fresh collections. Each row reports
20 timed pairs. The paired overhead is the median of the within-pair
differences.

| Build | Off median (ms) | On median (ms) | Paired overhead (ms) | Limit (ms) |
|---|---:|---:|---:|---:|
| In-memory direct | 444.993 | 458.212 | +4.725 | 22.250 |
| Spooled direct with bounded seal | 444.905 | 458.149 | −3.609 | 22.245 |
| In-memory direct with extraction cache hits | 395.424 | 393.188 | −0.261 | 19.771 |
| Semantic with loopback embedding stub | 196.035 | 192.334 | −1.825 | 9.802 |

All four paths stayed within their limits. Representative Linux and live model
qualification remain open.

### Measure extraction reuse

Enroll PostgreSQL collection builds with `MUNARIUM_INDEX_RECIPE=reuse@1` and
enable `MUNARIUM_PG_INDEX_BUILD_METRICS=true`. Compare a cold build with a
build after changing one source. Hold tenant, collection, extractor settings
and media types fixed. A repeat that reuses the entire logical version may skip
all cache probes. Use a direct build or a new logical recipe to measure a warm
extraction path. Compare chunk counts, extraction outcomes and citation
coordinates along with elapsed time and source bytes read.

`munarium_pg_extraction_cache_total` has a bounded `reason` label. `hit`
means the build used a previously stored extraction. `miss_absent` means the
scope had no row for the content digest. `miss_descriptor` means the scope had
that digest under a different extraction descriptor. `blocked_retention`
counts a refused scope or source read. `hash_mismatch` means fetched bytes
differed from the snapshot and can follow a miss. Counts are cumulative per
replica.

The key includes tenant, collection, verified content SHA-256 and extraction
descriptor. The cache retains eligible PostgreSQL text and coordinates under
source-blob storage policy. Deny-and-erase cleanup purges linked entries.
Embedding and artifact work still run when required. [Datastore recipe and retention](datastore.md#enroll-builds-in-the-reuse-recipe)

## 7. High-volume retrieval

Session retrieval prepares the query, may probe candidate collections, searches
selected collections with bounded fan-out, fuses results and constructs evidence.
`retrieval.searchConcurrency` defaults to 4 and is validated from 1 through 16.
The semaphore is per fan-out operation, not a global database admission controller.
Prepared query/vector work is shared across the fan-out, and results retain
deterministic ordering despite concurrent completion.

With `Q` simultaneous turns and `C` searches allowed per turn, potential concurrent
search demand can approach `Q × C`, before other pool users. Raising both client
concurrency and `searchConcurrency` can therefore just move the queue into the
database pool. The per-collection timer starts after the fan-out semaphore is
acquired; it does not include time waiting for that semaphore. Compare the whole
turn's time, not only the sum or average of measured child searches.

Tune in this order, retaining the quality key:

1. Confirm collection bindings, index readiness and permissions; fix skipped or
   empty collections before optimizing timings.
2. Bound unnecessary fan-out with appropriate collection routing/selection, then
   measure the overhead and recall effect of the probe stage itself.
3. Tune `candidateN`, `topK`, matching and fusion for the corpus. More candidates
   increase database/search work and merging; fewer can discard needed evidence.
4. Tune `searchConcurrency` against actual pool headroom and concurrent turns.
   Measure p95/p99 and throughput, not only a single fast query.
5. Compare PostgreSQL with Datastore using identical prepared queries and pinned
   logical versions, including warm, cold and mixed-build workloads.
6. Size Datastore L0/L1 from the working set, including historical pinned versions.
   Validate exact versus approximate vector recall and cold hydration separately.

`completion.contextCharBudget` governs how much retrieved text is sent to the
model. Reported hits can exceed the text that fits into context; lowering the
budget may reduce model latency while silently removing the evidence needed for
an answer. Similarly, many tiny collections can improve isolation but increase
probe fan-out and cache churn. Use [Retrieval sizing](retrieval-sizing.md) as a
corpus-specific method, not as a universal instruction to maximize every knob.

If the runbook uses Matrix or another evidence layer, measure that dependency
separately as well as through the Server turn. Distinguish source query time,
materialization/freshness, evidence verification and orchestration. A fast
document-search result says nothing about a slow governed data query. Evidence
reports expose layer outcomes/timing; use the dependency's own service/database
telemetry to investigate below that boundary.

## 8. AI query throughput and streaming

Model calls often dominate wall time. Increasing Server replicas cannot exceed
the provider's request/token quotas or eliminate model reasoning/generation time.
Track tokens per successful answer, completion attempts, provider failures,
verification outcomes and context size alongside answer latency.

The provider adapter uses a 10-second connect timeout and a 300-second request
timeout. Its bounded HTTP retries handle retryable responses, with up to two
retries on the normal adapter paths and bounded `Retry-After` sleeps. These are
code-level defaults, not Datastore query-timeout settings. One operation can
span multiple wire requests; the operation counter is not a network-attempt count.

A session may also call a model for query expansion. A truncated/empty completion
can trigger one re-ask at four times the original output ceiling, and configured
quote/citation verification can trigger corrective completions. Measure the
actual enabled chain and token totals rather than estimating each user turn as
one provider call. Do not reduce output ceilings until reasoning-heavy responses
become empty and then describe the faster failures as an optimization.

All replicas count the RPM and TPM limits of a provider configuration together
in PostgreSQL ([provider limits](../ops/clustering.md#provider-limits)). Daily
tier token reservations use shared storage, but explicit-model completions
without a tier bypass the daily tier cap. Embeddings and diagnostic calls have
different accounting paths. Use provider-side limits and observe actual spend
in addition to Server policy. See [Token budgets](../tokenbudgets.md).

Cached embeddings are per process, so new replicas begin cold; hits are excluded
from the real embedding-call counter. Completion records do not imply that
every provider-billed token is present in the reports, especially for failures
or calls outside session completion. Record the provider's usage export for paid
benchmarks and attach a dated pricing calculation outside the Server.

SSE exposes phase-progress events and the final turn outcome; it is not evidence
that provider tokens are streamed as they are generated. Measure time to headers,
first progress, first useful evidence and final answer separately. Receiving
progress sooner improves responsiveness but does not increase completed answers/s.
The current streaming handler can continue executing and persisting after a client
disconnects, so a timed-out client does not prove downstream work or spend stopped.
Avoid immediately retrying such a turn as if no work happened.

For many simultaneous conversations, use bounded admission, sensible client and
gateway deadlines, fair per-tenant request policies and explicit provider budgets.
Keep sufficient CPU/pool capacity for metadata/reporting while model calls wait.
Stage retries with backoff/jitter at the application boundary, respecting Server
and provider refusal semantics, rather than creating synchronized retry bursts.

## 9. Scale the service using measured bottlenecks

| Control | Implemented behavior | How to tune and validate |
|---|---|---|
| `MUNARIUM_MAX_CONCURRENCY` | Default 128 for each processor, at least 512; separate REST/gRPC ceilings per replica | Raise only if CPU, memory, pool and downstream capacity have headroom; count 503 overload and stream lifetimes |
| `MUNARIUM_CONTROL_RESERVE` / `MUNARIUM_HEAVY_CONCURRENCY` | Defaults 0 (off) and three quarters of the ceiling; carved out of, and bounded inside, each plane's ceiling ([admission classes](../ops/admission.md)) | Measure `munarium_admission_slots_in_use` and `munarium_admission_shed_total` by class before and after enabling |
| `MUNARIUM_DB_MAX_CONNS` | Default [from the processors and the database](../ops/clustering.md#pool-math), minimum 2; SQLx pool per replica | Include all API/worker instances, locks, admin/monitoring and migration connections in the database budget |
| `MUNARIUM_REPLICA_COUNT` | Default 1; enables shared-store validation | Set to the intended participating replica count; it does not start replicas or discover autoscaling changes |
| `MUNARIUM_REGISTRY_TTL_SECS` | Default 15 seconds | Measure configuration convergence after rollout; 0 is load-once behavior and unsuitable for changing multi-replica registries |
| `MUNARIUM_SHUTDOWN_GRACE_SECS` | Default 20 seconds | Coordinate drain/readiness and orchestrator termination grace; test long builds and streams explicitly |
| `MUNARIUM_INSTANCE_ID` | Unique process identity from configured/host fallback | Identify every replica in logs and persisted records; do not assign one ID to all workers |
| `retrieval.searchConcurrency` | Per-turn bounded fan-out, default 4 | Tune with concurrent turns and pool capacity, rather than in isolation |
| Datastore cache, worker, shadow and retention settings | Per-process storage/work controls plus shared catalog/rollout | Use the complete [Datastore reference](datastore.md#3-complete-environment-reference) |

For database connection planning:

```text
sum(pool limits of every API and worker process)
  + one for each process that executes runbooks, to renew their leases
  + monitoring, migration and administrative reserve
  < PostgreSQL connection capacity available to this deployment
```

Four replicas at pool limit 20 already reserve potential demand for 80 pooled
connections; this is not a complete budget for a database capped at 100.
High idle count does not imply high useful throughput, and near-zero idle count
does not by itself distinguish healthy utilization from pathological waiting.

Use `concurrent work ≈ completed work/s × mean time in system` as a steady-state
sanity check. For example, 20 answers/s taking 5 seconds on average implies about
100 simultaneous answers before retry overhead. This is not a reason to set the
admission ceiling to exactly 100: burst tolerance, service-time variance and
downstream constraints still need measurement.

Scale up when the measured bottleneck is per-process CPU, memory or cache capacity.
Scale out when independent work can use more replicas without saturating shared
resources. Separate builder and reader workloads operationally when build CPU,
disk or database use harms foreground targets. Keep the same logical data and
appropriate deployment/fleet configuration across them.

The current cluster supports multiple instances with one PostgreSQL database;
it does not supply automatic tenant/database sharding, read-replica routing
or a universal autoscaler. Servers can share database sessions
[through PgBouncer](../ops/connection-pooler.md). External autoscaling should consider backlog, request latency, CPU/pool pressure, provider
quotas and cold hydration, while maintaining the intended replica-count policy.
Consult [Clustering](../ops/clustering.md) for shared-state and recovery contracts.

## 10. Where improvement may be valuable

These are evidence-based engineering candidates, not claims of unimplemented
bugs or promises that each change will help every workload. Establish a baseline,
implement one change, and require correctness and quality to remain intact.

| Candidate | Current constraint/evidence | Measurement that would justify the work |
|---|---|---|
| Longer or workload-specific duration histograms | Shared buckets end at 30 seconds | Material overflow for provider/build workloads; improved tail visibility after change |
| Phase/queue-wait instrumentation | PostgreSQL build phases aggregate waits into their active phase. Uploads, direct preparation and provider wire retries need their own measurements | Unexplained end-to-end time or backlog that current metrics cannot attribute |
| More efficient interaction persistence | Fixed 1024-entry queue and one-row inserts per process | Sustained queue growth, drops or database write cost; compare batching/durable buffering with foreground latency |
| Bounded streaming buffers and cancellation propagation | SSE uses unbounded channels and work may continue after disconnect | Slow/disconnected clients increase memory or abandoned provider work; preserve terminal audit semantics |
| Bounded parallel extraction or staged preparation | Ordinary collection builds serialize source processing in a long transaction; direct builds retain prepared chunks in memory | Source/OCR waits, long transactions or high RSS dominate large builds; preserve deterministic identity and atomic activation |
| Improved bulk transfer scheduling | Sequential CLI chunks and per-chunk file processing | Spare server/storage capacity with a saturated single uploader; compare bounded streams and retry amplification |
| Adaptive/fair query admission | Per-plane request limits and per-turn fan-out do not reserve capacity by tenant/workload | Heavy users/builds degrade other tenants' p95 despite adequate aggregate capacity |
| Shared provider-rate coordination | Replica-split local windows approximate cluster limits | Provider 429s or unused quota under imbalance/autoscaling; compare accuracy and coordination overhead |
| Reduced database/report contention | Reports, coordination and many search paths share PostgreSQL | Slow aggregate reports or locks correlate with foreground tail latency; evaluate indexes, aggregation or service placement |
| Retrieval/cache/fusion improvements | Candidate counts, approximation, fan-out and cache working sets are corpus dependent | Better held-out recall/latency frontier, not merely lower milliseconds on a tiny warm corpus |

Source locations for reviewing these candidates include
[interactions](../../src/munarium-server/src/interactions.rs),
[session retrieval/streaming](../../src/munarium-server/src/sessions_api.rs),
[provider adapters](../../src/munarium-providers/src/lib.rs),
[provider instrumentation](../../src/munarium-server/src/providers_api.rs),
[collection indexing](../../src/munarium-retrieval-pg/src/collections.rs),
[direct preparation](../../src/munarium-retrieval-pg/src/direct.rs),
[jobs](../../src/munarium-server/src/datastore_jobs.rs) and
[reports](../../src/munarium-server/src/reports_api.rs).

## 11. Use the repository benchmark for the question it answers

The repository includes an ignored, manual
[PostgreSQL-versus-Datastore benchmark](../../src/munarium-retrieval/tests/benchmark_baseline.rs):

```powershell
# Run from server/ with MUNARIUM_TEST_DATABASE_URL supplied privately.
if (-not $env:MUNARIUM_TEST_DATABASE_URL) { throw 'Configure an isolated benchmark database first' }
cargo test -p munarium-retrieval --test benchmark_baseline --release -- --ignored --nocapture
if ($LASTEXITCODE -ne 0) { throw 'Benchmark failed' }
```

It creates a fresh benchmark tenant, loads 400 synthetic documents, builds an
index/artifact and measures prepared-query execution side by side. It reports
cold artifact hydrate/open/first-query time separately from warmed repeated-query
percentiles. It skips when the database variable is absent; a skipped measurement
is not evidence of performance. Use a disposable database: benchmark rows persist
even though temporary artifact directories are removed at test completion.

This answers an engine-level comparison question. It does not measure HTTP/gRPC
overhead, gateway load, bulk-upload throughput, production-scale corpus quality,
multi-replica serving, cloud object latency or AI provider response time. Do not
turn its relative speedup into a general Munarium capacity claim. Keep the raw
output, environment and dataset identity, and run the application workload as well.

## 12. Publish a performance result someone else can reproduce

Use the [frozen evaluation record format](frozen-evaluation.md) to pin workloads,
retain every planned outcome, compute auditable latency summaries, and bind
explicit measured claims to immutable results. The scripted pilot in that guide
qualifies the recording path only; collect and calibrate product samples separately.

For each candidate/baseline pair, retain:

- Build/image identity, topology, resource limits and complete non-secret settings.
- Corpus/query manifests, shape/runbook/index/artifact versions and quality keys.
- Offered/admitted/completed/good work, errors, timeouts and retry counts.
- Latency distributions and raw sample counts, with warm/cold conditions and stages.
- Queue/backlog changes, audit loss, CPU/memory/disk/network/database observations.
- Provider/model usage, retries, dated cost calculation and budget enforcement notes.
- Ingestion/index completeness, retrieval quality and answer-verification results.
- Restart, concurrent-build and rollback outcomes, plus untested conditions.

Compare like-for-like intervals and retain failed runs. If quality, audit coverage,
offered load or topology changed, explain the difference rather than describing
all timing movement as a speed improvement. Use the evidence to set a sustainable
capacity envelope and alerts, then remeasure when corpus size, model, deployment
shape or query mix changes.

Related guides: [Observability](../observability.md), [Clustering](../ops/clustering.md),
[Datastore](datastore.md), [Getting started](getting-started.md),
[Loading corpora](loading-corpora.md), [Retrieval sizing](retrieval-sizing.md),
[Creating a lab](creating-a-lab.md), [Token budgets](../tokenbudgets.md),
[Managing keys and secrets](managing-key-and-secrets.md),
[Deployment](../ops/deployment-runbook.md), [REST reference](../api/rest.md) and
[Server configuration](../../README.md#configuration-env-vars).

## 13. Run a named Server workload

Use [capacity.py](../../tools/capacity.py) from the repository root with
Python 3.10 or later. The [workload file](../../tools/capacity.json) fixes the
seed, sizes, duration per phase and objectives. Choose `smoke` for a functional
check. Reserve `small`, `medium` and `large` for an isolated, quiet machine with
an optimized build. The [first scale target](../../../docs/roadmap/scaling.md#decisions-needed)
defines what those runs test.

### Run the local suite

Use [capacity_suite.py](../../tools/capacity_suite.py) to include Matrix,
Lens, a quota check, cold and warm searches and a Server restart. The suite
owns the three child processes. It creates fresh tenants, disposable static
credentials and a local answer fixture. Only run it on an isolated test host.
The children use plain HTTP on loopback. No model files or provider keys
are needed.

1. Build `munarium-server` in `server/`, `munarium-matrix` in `matrix/` and
   `munarium-lens` with `--no-default-features` in `lens/`. Use
   `cargo build --locked --bin <name>` with the flag added for Lens.
2. On one disposable PostgreSQL instance with pgvector, prepare **two new
   databases**. Give Server its own migration and extension permissions.
   For Matrix, give `matrix_owner` its own `matrix` schema and only usage on
   `public`, following the [fixture grants](../../../matrix/fixtures/t0/sql/01-roles-and-schema.sql).
   Supply their private URLs in `CAPACITY_SERVER_DATABASE_URL` and
   `CAPACITY_MATRIX_DATABASE_URL`. Use `127.0.0.1`, the same explicit port,
   distinct simple database names and no query parameters. The programs run
   migrations. Dispose of both databases after inspection.
3. From the repository root, give the three executable paths, actual CPU
   and memory counts, PostgreSQL major version and a new output path.

```sh
python server/tools/capacity_suite.py smoke --server "$SERVER_BIN" \
  --matrix "$MATRIX_BIN" --lens "$LENS_BIN" --cpus "$CPUS" \
  --memory-mib "$MEMORY_MIB" --postgres 16 --output suite.json
```

The suite first runs the Server workload below. Its `raw`, `summary` and
objectives cover that workload alone. The extra phases have their own
observations. A failed check fails the procedure. Every receipt states that
the run supplies no capacity number. Check `not_run` for omitted scenarios
and `unmeasured` for missing signals and the smallest additions needed.

The suite reads the local Matrix ops listener and the Lens service listener
at the end of the component phase. The local Lens child has no bearer file.
A configured Lens requires its service bearer for a separate scrape.
An older Lens can return 404. A missing route or series leaves the
corresponding entry in `unmeasured`. A measured zero is a sample.
Server counter snapshots include `signals` on each side of the workload
and restarts. Compare cumulative counters only within one process.
Cache and source gauges are snapshots, with coverage limited to the
labels present in that scrape. Each label has its own gap. For example,
a DynamoDB pass says nothing about Cosmos DB or document pass sizes.

- **Components.** The suite registers one Matrix DataSource per named
  source. Smoke uses one for this check even though its workload reserves
  zero. A local DynamoDB protocol fixture throttles the first sync through
  its retry limit. Each source then supplies one fictional record.
  The suite matches job IDs to source, sync run, upload and refusal reports.
  `queued_age_seconds` samples the oldest queued sync while any are waiting.
  `throttling` counts Scan responses from the fixture. One refusal can
  follow several throttles. The suite compares the source counter in
  `matrix.signals` with that independent count when available. A complete
  DynamoDB scan can report response bytes. This fixture has no modification
  timestamp for a lag measurement.
- During that load, each scheduled Server search also submits two reranks
  to one driver worker. Lens must report its reference backend and return
  the expected model, scores, order and token count. `driver_queue_ms`
  measures time waiting for the worker. `service_ms` measures the HTTP call,
  including transport. For the fresh Lens process, `queue_ms` and
  `execution_ms` are cumulative reranking times across the phase. They
  come from distinct counters in `lens.signals`. The suite checks batches,
  items, tokens, admission attempts and expiries against the requests it
  sent. Each missing time remains null.
- **Quota.** The suite sets a zero request allowance on the busy tenant,
  verifies typed refusals and compares each neighbor's result with its
  earlier search. It clears the quota at the new revision and checks that
  the busy tenant can search again. The single-tenant case has no neighbor.
- **Cold and warm.** After setup and load the suite stops Server, starts a
  new process, checks readiness and records both process IDs. The first
  search for each tenant on that process is cold. Repeating those searches
  on the same process is warm. Both must match the original results.
  The two series never share a percentile. PostgreSQL and OS caches may
  still be warm.
- **Restart.** During eight seconds of alternating claim writes and searches
  the suite stops Server and starts it again against the same database.
  Each operation must succeed before and after replacement and see a
  connection error during downtime. A connection attempt can span startup.
  A typed `head-conflict` on a write or `overloaded` counts as a refusal.
  The driver never replays a write. It compares all acknowledged claims
  with durable facts, checks successful searches against their reference,
  checks a new answer and drains the audit report. Loss counters are
  checked separately for each process. This exercises one replacement,
  without a rolling fleet or a database restart.

### Run the Server limits trial

Use `limits` to exercise one local Server beside a second tenant. Every
receipt marks the run as a **trial**, including a long run on a quiet host.
A trial cannot qualify a higher setting. Use a disposable PostgreSQL database
with pgvector and migration permissions. Set `CAPACITY_SERVER_DATABASE_URL`
privately as above. This mode needs only the Server binary. It starts a local
answer fixture on a random loopback port and refuses port 11434.

From the repository root, supply the computer's CPU count and memory in MiB,
the PostgreSQL major version and an unused path.

```sh
python server/tools/capacity_suite.py limits --server "$SERVER_BIN" \
  --cpus "$CPUS" --memory-mib "$MEMORY_MIB" --postgres 16 \
  --size default --other-load shared --output limits-trial.json
```

- `default` expects the new defaults on a fresh database. For `upgrade`,
  supply a disposable database upgraded with existing data and retained
  cache and worker defaults. The driver checks those effective settings.
  With one live replica it previews both document switches and checks the
  cache growth estimate, the running worker identity and a refusal when
  two replicas are expected. It checks the retained limits again after
  preview. The receipt includes refusal counts and a digest of the running
  identity. The runner never accepts a change. Item 0128 stays open for
  operator acceptance, restart, and comparison of actual extraction and
  provider activity.
- `highest` requires one `--highest` argument. Use `-h` for the supported
  load settings. For example, `--size highest --highest evidence.rows`
  varies only the evidence page size. The active ceiling can be lower than
  the compiled maximum when one setting depends on another. For a deployment
  setting, the suite restarts the child, waits up to 65 seconds for the
  old heartbeat to expire and verifies the effective value before the
  windows. This checks that the setting takes effect. It does not show that
  the workload exhausted it. The case table gives a reason under
  `highest_exclusion` for other increases outside these five windows.
- Identify concurrent work with `--other-load shared`, `quiet` or `unknown`
  (the default). This is the operator's description of machine use.
  Run one trial at a time. Keep a short trial under ten minutes.
  Reserve `--full` for an isolated test machine with time and storage
  for five 120-second windows plus preparation and builds.

The short run uses two-second windows. The fixture generates a three-page
raster report, 1,000 workbook cells, 50,000 bytes of Word text and a ten-page
text PDF. The full mix has 300 raster pages, one million cells, 50 million
bytes of Word text and 1,000 PDF text pages. Both use the workload seed.
The scan contains rasterized bars. The trial does no OCR. A successful
upload establishes no extraction coverage. Workbook extraction needs the
isolated worker on 64-bit Linux.

Each window runs verified searches by the busy tenant, the same small
search by a neighbor and ops health checks beside one kind of large work.
The five kinds are simultaneous document uploads, queued direct builds,
long questions with retrieved context, sealed CSV pages and audit pages.
Before the windows, the runner declares a bulk session at its document
limit, cancels it and checks the named refusal one document above.
It completes a separate two-file manifest and retries the first part
to check that the count stays unchanged. The `bulk_manifest` receipt
distinguishes the declared total from the files stored.

Uploads use new paths on each iteration. Each build adds a small edition
marker to the input collection and must commit a new version.
The suite checks a source is absent before and after an interrupted PUT,
then repeats the upload and checks its identity, hash and length. It also
checks a search and a multi-collection reply at the byte limit and requires
the named problem one byte above.

The evidence check interrupts a raw upload. The full profile also leaves
one upload idle and sends another a byte at a time within the idle limit
until the overall deadline. With the defaults these waits add about ten
minutes (60 and 540 seconds). Each timeout must return HTTP 400 and name
the limit. After each failed upload both commit and manifest read must
return HTTP 409 with `evidence-not-committed`. The suite retries the full
body with the same grant, commits it and checks the returned ID, digest
and length. `evidence_recovery` records the byte count, retry result and
observed deadline times. The short profile skips both waits and leaves
item 114 open.

Read `limits` for the live report and `cases` for the boundary plan. The
[case inventory](../../tools/capacity_limits.py) joins the live report to
the [compiled ranges](../../src/munarium-server/src/limits_snapshot.txt).
A null maximum means no additional configured ceiling. A reason explains
clamping, internal processing or a case outside this trial. Entries under
`open` remain untested. Only `boundaries`, `recovered`, `evidence_recovery` and the recorded
`phases` describe work performed. A plan row alone proves no refusal.
Check `phases` for counts, raw times, overlap, wrong answers and refusals.

The neighbor's p95 must be at most 1.5 times its solo p95. Both need at
least 20 successful samples. Small searches must match the reference, every
health check must finish within one second and unexpected errors must stay
at or below one per thousand. Only HTTP 503 with the `overloaded` problem
counts as expected shedding during load. Every large worker must succeed
at least once. The proposed RSS bound adds the shared request pool and one
working allowance per concurrent client to warmed idle memory. Ordinary
working buffers sit outside that pool. The OS high-water mark covers the
Server process since startup and excludes PostgreSQL and child workers.
For an excess, the receipt gives the first window over the bound and a
possible cause. Subtracting idle RSS and the pool's largest reservation
from peak RSS gives a lower bound on growth outside that reservation.
The peaks can occur at different times. This check needs Windows or Linux
with procfs.

Exit 0 means the procedure finished within the targets. Exit 2 with a
`missed` receipt means at least one target was missed. Exit 1 records a
failed step and exit 3 an interruption. Keep the receipt when a target
is missed. Do not infer a capacity number from either result.

### Run against an existing test Server

Use a disposable, single-replica PostgreSQL Server you own with its PostgreSQL
source store, static authentication, capability signing and
`MUNARIUM_TOKEN_REVOCATION_CHECK=true`. Run the client on the Server host in
the same network namespace. It starts a temporary Ollama stand-in on loopback
and registers only that endpoint for the answer. No model, model key, Matrix
or Lens is needed. Keep the ops listener private. Both URLs default to
loopback-only access. For a named HTTPS listener supply its exact hostname
again with `--allow-host`. Use a trusted certificate. No redirects are followed.

Supply a private JSON array via `CAPACITY_CREDENTIALS` or `--credentials FILE`.
Each object has two string fields, `rw` and `mgmt`, holding the static tokens of
one fresh tenant. Put the busy tenant first. Use one pair per tenant, with
a second pair for the foreign read check on the single-tenant workload.
Smoke needs two pairs. Keep the file outside the checkout. Set the shell
variables below to the deployed binary's SHA-256, available CPU count and
memory in MiB. Supply the actual PostgreSQL major version and initial cache
state. These are operator inputs. The runner reads the Server version, live
limit values, admission capacities and pool ceiling independently.

```sh
python server/tools/capacity.py smoke --target http://127.0.0.1:8080 \
  --ops http://127.0.0.1:9090 --server-sha256 "$SERVER_SHA256" \
  --cpus "$CPUS" --memory-mib "$MEMORY_MIB" --postgres 16 --cache cold \
  --output smoke.json
```

Choose a new output path for each run. The runner creates fresh names, uploads
fictional documents, checks chunk counts before approving each verified cutover
and leaves the durable records for inspection. It closes its own connections
and stand-in. Dispose of the isolated deployment when finished. There is no
collection delete API. Never point a later application at a fixture runbook.

### Run a level case

The workload file also holds four level cases: `level-small`, `level-medium`,
`level-large` and `level-xl`. Each gives the sizes of a scale level, its mix
of ten kinds of request in thousandths of a request a second, a sustained
window, a peak window at twice the rate and the acceptance of the level. The
names differ from `small`, `medium` and `large` on purpose. Those older cases
are many times smaller, and their receipts say nothing about a level.

Use the command of the previous section with a level name. The runner builds
the fixture through the API, offers the mix at the sustained rate and then at
the peak, and looks up the audit record of every request it counts. It reads
the audit report by its cursor, so records of one instant are not skipped.

```sh
python server/tools/capacity.py level-small --target http://127.0.0.1:8080 \
  --ops http://127.0.0.1:9090 --server-sha256 "$SERVER_SHA256" \
  --cpus "$CPUS" --memory-mib "$MEMORY_MIB" --postgres 16 --cache warm \
  --divide 10 --seconds 120 --peak-seconds 60 --tenant-prefix "$TENANT_PREFIX" \
  --output level-small-shape.json
```

`--tenant-prefix` names the tenants for the Code Mode runs: tenant i of the
credentials is the prefix followed by i, counted from 0. Without it, or on an
installation that does not offer Code Mode, the Code Mode runs do not start
and the run misses their rate; the limits below say what they need.

For a level give `--ops` once for each Server of the run: one, or N with
`--servers N` or in a run `--variant servers-N`. Each tenant's setting of the
number of Servers must be that one. The runner refuses another number, and two
addresses
that answer for one process (`munarium_process_info`). It adds the counters
together and looks for lost audit records Server by Server.
A level is measured with `MUNARIUM_GATE_READS=keyed` on every Server; the
default is `full`. Before and after the two windows the runner asks each
Server whether its stored claims are checked (`munarium_claims_checked`) and
how it read lineages for the checks of appends
(`munarium_gate_reads_total`). `append_checks` in the receipt gives both for
each Server, in the order of `--ops`. `level.not_reached` names a Server on
which the claims were not checked, an append was not checked by key alone, no
append check was recorded, or no process of its own answered before and after
the windows. A run with such an entry shows a shape, no level. The last of
these also fails the run, because a Server that was replaced, or that another
address answers for, may have counted a difference that is not seen. Before
the first measured run of a level, run the same fixture once with `compare`:
`equal` rises and `different` stays 0. A read by key that differs from the
whole read fails the run.

Servers on other machines reach the models' stand-in of the run at
`--stand-in-host`, an address of the machine that runs the load; without it
the stand-in listens on loopback only. The stand-in has no authentication:
name an address of a network that only the test installation can reach.
`--progress FILE` rewrites FILE every ten seconds with the stage of the run,
the start of each window and the outcomes so far. The receipt gives for each
window its start, the delay of the load program before a request left
(`load_delay_p95_ms`, `load_delay_max_ms`) and, for each kind, the requests
planned, started, failed and not started in every ten seconds
(`every_10_s`); `late` counts those that the load program itself was too late
for.

#### A run with a loss

A run with a loss is a run during which something else takes a machine or a
process away and brings it back. Start it with `--loss-record FILE`. The
runner causes no loss and repairs nothing. After the two windows it waits,
up to `--loss-wait` seconds (7,200), for FILE:

```json
{"lost_utc": "2027-01-02T10:20:00Z", "returned_utc": "2027-01-02T10:30:00Z",
 "repaired_utc": "2027-01-02T11:05:00Z"}
```

Write it when the repair has ended, with the three times in this order; the
runner takes a record only when it has all of them. Then the runner looks up
the audit records of the windows and reads back what the windows wrote: each
acknowledged append by its lineage, sequence number and key, and each accepted
document as an original with its digest. `loss` in the receipt gives what is
`missing` or `wrong`, and what was `unread` because the read itself failed. An
unread lineage is given with the sequence number and key of each acknowledged
append, the keys of those without a reply, and `before`, the newest sequence
number of before the windows. It also lists the accepted documents that are in no index version in use, or in
the private collection, for which the Server gives no original to the run's
users, and the uploads that got no reply. The audit records of the reading
back are counted apart (`read_back_without_audit`) and change no grade of the
windows. Without a record the reading back is made when the wait ends, and
what it finds settles nothing: `read_back` is then `open`.

`loss.conditions` says what the runner can see, each as `met`, `not met` or
`open`:

| Condition | `met` when |
|---|---|
| `load_kept_up` | the recorded loss lies in the sustained window and, from its ten seconds on, the load program was too late for no request and started at least one in every ten seconds that had one planned; `open` without a record |
| `ran_to_the_end` | the run completed |
| `answers_right` | no check of an answer failed and no read by key differed |
| `read_back` | everything acknowledged was read back and no audit record is lost, neither of the windows nor of the reading back; `open` without a record, or while a list or `unread` has entries |
| `peak_meets_objectives` | every kind met its rate and time objective in the whole peak window; `open` for a run with other sizes, windows or kinds than the level's, and for every run with `--queries common` |

`loss.verdict` is `not passed` when one condition is `not met`, and otherwise
`open`. The runner never says `passed`, because it does not see the machines
or what was there before the run. Whoever runs the test closes the verdict
with `loss.left_to_the_script`: that the machine stopped, and any promotion;
that the facts and originals from before the loss are the same after the
repair; that every listed and unread document, which was acknowledged, is
there with its identity and digest; that every acknowledged append of an
unread lineage is there under its sequence number and key, and above its
`before` there is no key twice and none that is neither acknowledged nor
unanswered; that every unanswered upload is wholly there or wholly absent; and
that the repair ended. The runner's last sample of each Server's counters and
process is taken before it reads back. The ordinary grade stays in the
receipt beside the verdict. A run with a loss usually misses it in the
sustained window, and the exit code follows that grade.

`--divide N` divides the sizes and the rates by N. `--seconds` and
`--peak-seconds` shorten the two windows. Such a run keeps the ratios of the
level and shows a shape: how the kinds behave together and what fills first.
It shows no level, and the receipt says so. Leave the three options out for a
run at full size.

A level states two more sizes: `document_kb`, the size of a document in
thousands of bytes, and `turn_collections`, the number of collections that a
turn searches. Each document is a Word file of exactly the size of the run.
It carries ten short passages as its text and one part of filler, which the
Server stores with the file and does not read as text. The parts lie in the
file without compression, and the filler is made of bytes that deflate
shortens by less than half a percent in a document of 500,000 bytes. What a
store does with the bytes at rest, the runner does not see. With such
documents a run can show upload, storage and reading of originals at that
size; whether it did is in the counts of its windows. Its indexing is the
work of ten passages a document, which is far less than a text document of
that size gives.

For the turns, the collections that all users of a tenant may read are
divided into groups of `turn_collections`, each with a runbook of its own.
Collections that are left over, fewer than `turn_collections`, join the last
group, and the collection private to one user joins it as well. So a turn
on the last runbook of a tenant searches up to `turn_collections` minus one
more than the others: at the level's three, four or five. A session is
opened on one of the runbooks, and a turn must name as searched exactly the
collections of its runbook that all users may read.

The collections are spread over the tenants like the load. The first tenant
has the share of them that it has of the requests, `hot_tenant_percent`, and
the others share the rest evenly: 60, 20 and 20 at medium. At full size
every tenant has at least the collections that a turn searches and its
private one. A variant run that sends the load otherwise has the same
fixture. A divided case can have too few collections for that. Then the
least for a tenant is two, and the first tenant still has its share where
the others keep two: medium divided by ten has 6, 2 and 2. A tenant with
fewer collections that all users may read than a turn searches has turns
over all it has, and the receipt names that under `not_reached`.

A level also states `vector_collections`, the number of its collections with
learned vectors, and `vectors_in_largest`, whether the largest collection is
one of them, which is so at extra large only. They are spread over the
tenants in the same way: the first collections of each tenant that all users
may read, after the largest collection where it is not one of them. What a
tenant cannot hold of its part goes to the tenants that have room. Each of
them but the largest collection holds the mean number of documents of a
collection of the level at full size, also in a divided case: 100,000
passages at small and medium, 60,000 at large and 40,000 at extra large. The
other collections share the remaining documents. Two exceptions. A divided
case has as many such collections as its public collections can hold, which
can be none. And the size of the level holds only where it makes no
collection larger than the largest one and leaves every collection a
document. In a divided case where it does not, every collection but the
largest holds an even part of what the largest leaves, with learned vectors
or without; medium divided by 21 is such a case. The first tenant of a
divided case may also have no room for such a collection beside its largest
and its private one, and then the next tenant has it.

The runner gives these collections their vectors itself, from its own
stand-in. No model is called. The stand-in answers the three routes of an
[inference endpoint](inference-endpoints.md) on loopback: it computes each
vector from the text alone, 768 values as Lens gives, so the same text has
the same vector in every run, and each score from the question and the
passage. After the index of the fixture is built, the runner names the
stand-in as the source of each tenant in a provider configuration that is
declared as a test backend, lets the Server check it, binds each such
collection to it, builds the vectors in an index build job and puts them
into use. The installation needs `MUNARIUM_INFERENCE=enabled` on every
Server, one Server that builds (`MUNARIUM_DATASTORE_BUILDER=enabled`) and
`MUNARIUM_OUTBOUND_TLS=optional`, because the stand-in speaks plain HTTP.
A run with such collections shows the Server and the database with vectors
of that size. It shows neither the quality of answers nor the time of a
model, and `level.notes` in the receipt says so.

A quarter into the sustained window the runner builds the vectors of one
such collection once more: the first one of the first tenant that has any
gets one new document, a job builds a new index for it beside the index in
use, with the vector of every passage asked for again, and the runner puts
the new index into use. The Server does that from the index without learned
vectors only, so for the moment of the change the collection may answer from
the earlier index, from the index without learned vectors or from the new
one. An answer from the index without learned vectors is counted apart
and fails nothing then. A request that was sent after the change ended has the new index only.
Any other answer from such a collection that learned vectors of the index in
use did not give fails the check of content. A search shows it in its
envelope, which names the index and vectors of 768 values in the semantic
space of the collection. The envelope does not say whether scores were
applied: the collection requires them, and the Server scores two hits or
more only, so searches with fewer hits are counted under
`searches_without_scores`. A turn names both stages for each such
collection, the scores as applied or as not applicable where too few of its
passages were among the first of the turn.

Where a collection with learned vectors of the case holds 500,000 passages or
more, as at extra large, the stand-in gives every vector of the run structure:
the text picks one of 1,024 topics, and three of every four values are the
topic's. The graph of an approximate index finds little among random
directions, which no embedding of text is. Otherwise the directions are random.
The receipt names the kind under `vectors.kind`, and a fixture is used again
only with the kind that built it. The runner takes 500,000 from the Server's
default of `MUNARIUM_DATASTORE_VECTOR_APPROX_THRESHOLD` and does not read the
setting: under a lower one, a graph can be built over random directions.

An installation that serves from [sealed index files](datastore.md) is run with
`--parts N`. It needs `MUNARIUM_RETRIEVAL_MODE=datastore` on every Server and a
Server that builds. After the fixture the runner builds the index of every
collection, prewarms it, puts it into the serving place and switches the
collection to it, with up to N build jobs under way at once; each builder runs
one job at a time. Where search Servers, or an expectation of the operator,
still have to open an index, the runner asks again for up to 15 minutes. With
learned vectors, `--parts` is for an installation without separate
[search Servers](../ops/search-servers.md): these open a new version only for an
activation that waits, and the build in the sustained window promotes first. The
runner refuses such an installation before it ingests anything. An expectation
that a staged index is open before its promotion stops that build the same way,
and the runner does not check for one. A
collection that is switched already is left as it is, so a later run on the
same fixture builds nothing. Before the windows every public collection is
asked once, and from then on every search asks for the `execution` object of
its reply: a search that PostgreSQL answered fails the run as `parts`. The
receipt gives the builds under `parts` and, for each window,
`searches_answered_by`. The build in the sustained window makes the index files
of the new version before it puts it into use. A turn's reply does not say
which engine answered its searches. The receipt does not say whether a version
is one complete artifact or a head with
[kept parts](datastore.md#indexes-in-parts): that follows
`MUNARIUM_DATASTORE_PART_PASSAGES` and what changed since the version before,
so record the setting with the results.

`--stand-in-port N` fixes the loopback port of the stand-in. The Server
counts the address of a source into the identity of its vectors, so a
fixture with learned vectors is used again only by a run whose stand-in
listens at the port of the run that built it. Any other run is refused as
`fixture with learned vectors from another address of the stand-in` before
it sends anything. Name the port in the run that builds a fixture you keep.

The words of the searches and turns decide much of their cost: a word that
few passages hold is found at once, and a word that every passage holds makes
the search rank every passage. The case therefore states shares
(`query_mix`), which are assumed and not measured on a deployment:

| Share | Words | Passages that hold them |
|---|---|---|
| 50 % `rare` | a document's folio number and route | at most the ten of that document |
| 40 % `tenth` | the same and the number of one passage | that number is in a tenth of all |
| 10 % `common` | the same and `folio` | `folio` is in every one |

The seed of the case fixes, for each tenant and kind of request, the sequence
of these kinds and of the documents that they name. The load program's workers
take the sequence's places in the order in which they take up the requests, so
a run with another order, or with other open sessions, gives a scheduled
request other words. A request that is then not sent has used its place: the
shares are exact over each whole ten places, and those of the requests sent can
differ. Only documents of the build are named. Before the windows the run asks each public
collection without learned vectors for the folio and route of one of its
documents, and ends unless that document is among the hits. A level passes only on all its searches together. The receipt gives
the shares under `level.words` and, for each window, the times of searches and
turns apart for each kind of words. `--queries common` asks every time for
`orchard cedar harvest`, three words that every passage holds. That worst case
is worth running and reporting; such a run shows no level and decides nothing.

`--document-kb N` and `--turn-collections N` set another value for a run.
The receipt then names each under `not_reached` with the stated and the run
value, and the run shows no level. A size that cannot hold the ten passages
is refused.

The receipt gives the bytes of the build and those of the two windows
apart, under `bytes.fixture` and `bytes.windows`. Each holds the documents
of the uploads that left the runner whole (`documents_sent`, and
`documents_sent_base64` as the requests carried them), whatever the answer
was, and the documents that the Server accepted (`documents_accepted`). An
upload that failed before it had left counts in neither. The windows also
give the bytes of the originals that were read and had their digest
(`originals_verified`). `stored_before` and `stored_after` hold for each
tenant what the installation counts as its stored content: for the build
before its first document and after the index is built, outside the times
of the build, and for the windows before the first and after the second. A
run on a fixture that an earlier run built has loaded nothing, and its
`bytes.fixture` is null. The count is the `used` value of
`quota.stored_bytes` in `/v1/limits`. It covers sources and evidence content
and no index, and the Server reports it only for a tenant that has a limit
on stored bytes; for any other tenant the entries are null. Give the tenants
of a run such a limit, far above their size, when the run is to show the
stored bytes. A reading that fails ends the run as any failed request does.
The receipt then keeps what the runner counted and the readings made before,
and the entry of the failed reading is missing; null is the answer of a
tenant without the limit. What the object store itself holds is read from
the object store.

`--generators N` writes the fixture with N processes side by side, on the
machine of the run. The documents are divided among them by their numbers,
and the lineages by their place in the list of lineages. A lineage is
created and filled by one writer alone, which appends its facts one after
the other, so the order of a lineage is the order of its appends. Each
append must be acknowledged with a higher sequence number than the one
before, also with one writer; a run fails with `history` when one is not.
After every build, with one writer or with several, the run reads the newest
50 facts of every lineage and compares them with what its writer was told.
They must be exactly the newest acknowledged facts, none missing and none
added, and no two lineages may be the same; otherwise the run fails with
`facts`. What that reading showed is what the run knows of a lineage when
its windows begin: the newest 50 facts, not the whole lineage.
The fixture is the same whatever the number: the same documents in the same
collections under the same digest of the list, and the same lineages with
the same facts in the same order. The receipt names the number under
`fixture.writers`, and so does the file of the fixture. The writers read no
audit report and get no credential of a manager. The run looks up the
records of all their requests, because the pages of the report would else be
read once for each writer, and it reads as deep as they lie, because the
other writers go on while one reports. A writer reports what was
acknowledged when five seconds have passed since its last report. It looks
at the time after each request, so a slow request makes a report later.
Each report of documents carries the bytes that were sent and accepted
since the report before. A writer that reports a failure, whose process
ends in any way but well, or from which no whole report arrives for 120
seconds ends the build, and the other writers are stopped. A report that
stops in the middle counts as none. The time that the run spends reading
the audit report is not counted as silence of a writer.

The receipt of a build that failed counts the documents, bytes and facts
that the writers had reported. `bytes.fixture` holds those bytes and
`stored_before`, and no `stored_after`, because no request is made after
the failure. `fixture.unreported_writers` is the number of writers that
were stopped before their last report, whose last requests are in no count.
A writer that could not be stopped does not change the failure of the
build; `fixture.writers_left_running` then says how many processes may still
run, and `fixture.readers_left_running` how many of the threads that read
their reports. The refusals that came before any record are under
`pre_capture_refusals`, those of the writers among them. The records that were not yet compared
when the build failed are not compared after it; earlier ones may have
been. The two windows are still offered by one process, whatever N is.

`--fixture FILE` keeps a built fixture for later runs. Building a level
through the API takes hours, and the mix and the runs of the variants need
the same fixture. The run that finds no such file builds the fixture and then
writes the file: the prefix, the collections of each tenant with their
documents and the sources that the Server gave them, and the lineages with
what the replies to their appends showed, which is the number of facts, the
highest sequence number and the newest 50 facts. It holds no credential; it
names things of that installation, so keep it with the receipts. Every later
run that names the file ingests no document of the fixture again and builds
none of its indexes. Its windows ingest their own documents and build the
vectors of one collection once more, as in any run. The file lists what the
windows of each run added to the collections with learned vectors, also
uploads that no reply answered, so that a later run knows those documents
when an index gives them. The file
also holds the two sizes above, and a run with another document size or
another number of collections for a turn does not fit it. A file that an
earlier form of the runner wrote is refused as `fixture of an older layout`:
its collections are spread over the tenants in another way, or it says
nothing of their learned vectors, so build the fixture again. A later run
finds the learned vectors in use at the Server and asks for none of them
again; only its build in the sustained window does. It refuses, with
`fixture`, a collection whose source, models, stages or semantic space at
the Server are not the ones of the build, or whose stages are not both
required.

Such a run first checks the file by itself: it is of the same level, divisor
and sizes, every tenant has the collections that the level gives it, every
document number is in it once and in the collection where a build puts it,
every lineage is in it once, and it matches the digest that it carries of
itself, so a file changed by hand is refused. The runner generates the first document of each collection again
and compares its digest with the file. For the other documents it takes the
digests that the file holds, as the run that built the fixture sent them; a
generator that differs only in later documents is not found by this. Then the run reads
from the Server with its credentials, for every tenant: the settings, a
search in each collection, which must answer with a document of that
collection under the source in the file, and the newest 50 facts of each
lineage. These must reach the highest fact that the file knows, be as many as
it knows up to 50, and carry the keys that it holds. Facts above the highest
known one are what a run that ended early left; they are taken as read. Facts
below the newest 50 are not read again: the receipt says so under
`not_reached` and gives the number of facts read under
`fixture.facts_read_again`. A file that does not fit fails the run with
`fixture` before the run changes anything: it has only read, no provider is
set and no token is issued.

Only then the run sets its own answer fixture as the provider, issues fresh
tokens, starts its own sessions and seals its own table. Before its windows
it writes into the file which document numbers it takes and a mark for the
keys of its appends, so a run that ends early leaves nothing that the next
run writes again. After its windows it writes what it then knows of each
lineage. Each time the file is replaced as a whole, through a file of its own
beside it. The receipt gives under `fixture` whether the fixture was used
again (`reused`), how many runs used it before (`runs_before`) and how many
document numbers they took (`documents_before`); a used fixture is larger
than its case by what those runs appended and ingested. Use one run at a
time on a file, with the same credentials in the same order, and build the
fixture again after a change of the runner's documents.

A window holds the whole requests that a rate gives: the rate in thousandths,
times the factor of the window, times its seconds, divided by 1000 and rounded
down. A kind that gets less than one request is named as not reached. The
command above offers, in each of its two windows, 4 turns with an answer, 3
turns without, 15 session requests, 8 originals, 48 searches, 120 fact reads,
8 appends, 12 Code Mode runs, 1 document and 18 list requests; with
`--divide 100` the turns, the appends and the document would get none.

Dividing never goes below two users and two collections for each tenant, one
document for each collection and one lineage for each tenant. A single lineage
holds every fact. The largest collection holds its stated number of passages,
but never fewer than the mean of the collections; it is the first collection
of the busy tenant, and no other collection holds more. The receipt records
under `fixture` what was built and names a difference from the case as not
reached. There it also states the
layout: `collections_of_tenants`, `vector_collections_of_tenants` and
`vector_passages`, the fewest and the most passages of a collection that the
level gives learned vectors.

Every receipt carries three digests. `tool_sha256` is the digest of the
runner's own file and `file_sha256` the one of the workload file, both taken
with the line ends of the repository; they stay the same as long as the two
files do, so receipts are of the same runner only if both agree.
`workload_sha256` is the digest of the case as the run used it. It differs
between the runs of one level on purpose, because a variant run, a divisor
or a shortened window changes the case.

The acceptance is the same for every level:

- At least `success_per_mille` of the planned requests of each kind succeed,
  in both windows. A request succeeds only when it completed and each of its
  audit records was found with its status. A quick refusal, an error and an
  answer without its record are not successes.
- The 95th percentile stays within `light_p95_ms` for session requests,
  originals, fact reads and lists, within `search_p95_ms` for searches and turns and within
  `write_p95_ms` for appends and documents. Turns use the local answer
  fixture, so their time holds no model time. Starting and closing a session
  and issuing a token write; the runner holds them to `light_p95_ms` all the
  same, which is the stricter of the two limits and a choice of the runner.
- No answered request lacks its audit record, and no check of content fails.
  A record counts when it carries the status of the answer. An admission whose
  outcome is not recorded by the end of the wait is a missing record. A
  refusal needs no record, because a Server may refuse before it writes one:
  an overload or a minute quota at the door, a Code Mode call that the
  endpoint refuses, or a refusal that the tool returns inside a good reply.
  Where the pages that the runner reads for the other records show the record
  of such a refusal, it must carry the status of the refusal; for the tool
  that is the status inside the reply, not the HTTP status. Where they show
  its admission, the request was admitted, and its outcome must follow like
  that of any other request. The refusals of which those pages held no
  record are counted in `refusals_without_record`. The
  checks of content: the reply to a session start carries an identifier, and
  the reply to a read or a close names that session, its user and its state; a
  turn names its session and carries an answer only when one was asked for; a
  fact read returns the newest facts of the lineage asked for. Each fact names
  that lineage, is accepted, follows the one before it and has a key of its
  own. A fact whose write was acknowledged carries the key written under that
  sequence number, and any other fact carries a key whose write is under way.
  The answer reaches at least the newest fact acknowledged before the read
  began and leaves out no acknowledged fact between its first row and its
  last; an append that arrives during the read may be in it or not. For this comparison the runner starts with the newest
  50 facts of each lineage, read after the build or from the file of the
  fixture, and adds every fact that the run writes. When it holds more than
  2,000 facts of a lineage it keeps the newest 1,000. An original is answered
  with 200, carries the digest of its citation in `x-content-sha256`, and its
  bytes are the document that the runner ingested under that path. A Code
  Mode run counts the ready rows of the tenant's table: the reply is marked
  `derived`, gives that number and the number of rows, and names the table,
  the program and the result by their digests. A refusal that the tool
  returns inside a good reply counts like the same refusal of a native
  route. A reply that does not answer the call fails the check: another
  call's number, an error member, or a result or refusal of another form.
  Code Mode runs are held to no time limit of the level; their times are in
  the receipt.

In the receipt, `level.windows` holds one row for each window and kind with
`planned`, `offered`, `started`, `succeeded`, the refusals and errors, the
requests that did not start and the percentiles. A request does not start for
one of two reasons, counted apart: its worker came too late (`not started`),
or what it needs was not there in time, such as an open session
(`unavailable`). Neither is sent late. `phases` gives for each window its
length and, as `drain_seconds`, how long the last answers took after it.
`level.not_reached` names everything the run does not show, item by item: a
kind the runner cannot send yet, a rate or a time that was missed, requests
that did not start for either reason, divided sizes, a fixture that differs
from its case, a shortened window, each variant with what was run of it and each
place where the fixture differs from the level.
`level.shown` is true only when that list is empty and no objective was
missed. `capacity_statement` and `capacity_number` stay as for every other
case. `level.notes` states what holds for every run of a level and belongs
to every sentence that is written about one: ten passages a document, facts
written through the API, answers from the stand-in and, with learned
vectors, vectors and scores from the stand-in. A note keeps no run from
showing its level.

`fixture.vectors` states the learned vectors of the fixture: their source,
its address, the values of a vector, the collections, the passages, the
time of their build and the semantic space of each collection. `vectors` states what the run did with them. `renewed`
is the build in the sustained window: tenant and collection, the passages
before and after, when it started and ended in seconds from the start of
the window, the time of the build, the time of the change and, as
`within_the_window`, whether it ended before the window did. `stand_in`
counts what the stand-in was asked for since the run began and gives the
time that 95 of 100 of its answers took. `windows` holds for each window
the searches and turns that learned vectors answered, counted as every
kind is. `answers_from_the_earlier_index` counts the answers during the
change, `turns_without_scores` the turns in which too few passages of
such a collection were among the first, and `searches_without_scores` the
searches of such a collection with fewer than two hits. A case without such collections has
no `vectors`, and `level.not_reached` says that the run shows nothing of
searches with them; a build that did not end within the window is named
there too.

Limits of the present runner:

- It sends all ten kinds. A Code Mode run needs what the installation and
  the tenant switch on: MCP with tool sets, a worker, the set `evidence` and
  the tenant's switch ([Operate Code Mode](../ops/code-mode.md)). It also
  needs `--tenant-prefix`: tenant i of the credentials is named by that
  prefix and i, because a sealed table carries the name of its tenant.
  Before the windows the runner seals one table of 1,000 rows for each
  tenant, issues a token with the set `evidence` and the scopes `mcp`,
  `evidence_read` and `evidence_code`, and calls `describe`. Where the name
  is missing, or that call says that Code Mode is not offered, the Code Mode
  runs of that tenant do not start. They are counted as unavailable with the
  reason, and the run misses its rate. Not offered means: the endpoint is
  not served, the set is not granted or not served, or the switch is off.
  Any other failure of that call ends the run.
- An original is opened as a search or a turn of the same run cited it: by
  collection, source, digest and index version. The runner keeps one
  citation for each document and takes none from the collection that is
  private to one user. It keeps a citation only when the whole answer that
  carried it has passed its checks. Before the windows, and outside their
  counts, it sends one search for each original that a tenant is planned
  to open, each with words of another document, spread over the
  collections that all users may read, as far as the tenant has documents.
  The originals are then opened one document after the other. `originals`
  in the receipt gives the number of documents with a citation (`cited`)
  and the number of different documents that were opened (`opened`). A
  search may return another document than the one whose words it used, so
  compare `cited` with the originals planned. With few different documents
  the windows open the same ones again and again, and their times say
  little about originals that no cache holds. An original with no citation
  yet does not start.
- A document is not a natural text. Its ten passages are short sentences
  of the runner, and the rest of its size is filler. Times of extraction
  and the number of passages for a byte are those of this fixture, not of
  a deployer's documents.
- Learned vectors and scores come from the stand-in. Its vectors have the
  size of those of Lens and no meaning: passages that say the same are not
  near each other. The time of a search then holds the work of the Server
  and the database for vectors of that size and a few milliseconds of the
  stand-in, and no time of a model. The vectors of the fixture are built
  one collection after the other.
- It writes lineages and facts through the API, which is slow at full size.
  `--generators` divides that work among processes of one machine, and
  `--fixture` lets later runs use what one run built. The run holds a row
  for each document of the fixture in memory and in the file of the
  fixture: some hundred bytes each, so more than a gigabyte for the six
  million documents of `level-large`. A run that fails
  while it builds leaves no file, and its documents stay in the tenant.
- One generator process offers the whole mix with at most 512 threads. That
  is a limit of threads, not a statement about load. A generator that falls
  behind shows as requests that did not start. Whether one process carries
  `level-medium` is shown by its first run at full size.
- One run is the mix or one run of a variant. No receipt reaches a variant,
  since a variant is several runs; see below.

`--variant` selects one run of one of the seven variants of a level:

| `--variant` | Variant | What the runner changes |
|---|---|---|
| `only-<kind>`, for example `only-search` | each kind alone | only that kind is sent, at its rate in the level |
| `even-tenants` | hot tenant and even spread | the requests of each kind go to the tenants in turn, so in each window the numbers of the tenants differ by one at most; the mix without it is the hot run |
| `hot-lineage`, `16-lineages` | hot lineage and spread over 16 | fact reads and appends go to the first lineage of each tenant, on the hot tenant the largest, or to its first 16 |
| `quota-on`, `quota-off` | request quota on and off | nothing: you set the quota in the installation |
| `audit-stop` | audit count and sudden stops | nothing: you stop and start the processes |
| `servers-1`, `-2`, `-4`, `-8`, and `-16` for `level-xl` | the numbers of Servers | nothing in the mix: you run that many Servers. The setup requires that the scale report states that number of replicas |
| `one-tenant` | one tenant alone | every request goes to the largest tenant |

The runner refuses a run that would send no request in either window,
`even-tenants` and
`one-tenant` for a level with one tenant, and `16-lineages` when a tenant has
fewer than 16 lineages after `--divide`. The receipt carries the run as
`level.variant`. In `level.not_reached` the variant of the run reads
`one run of it` with the run's name, and the other six read `not run`. For the
runs that only the installation can set, the entry also says that the setting
was declared by the operator and not checked by the runner: record the setting
with the receipt. For a `servers-` run the setup checks the configured
number of replicas and not which Servers took part, and the entry says so.
If the setup did not confirm the number, because the run ended before the
check or at it, the entry says that the number was not confirmed.
Every Server of such a run must reach the answer fixture, which listens on
the loopback address of the machine that runs the client; run them all on
that machine and in its network namespace. Without `--variant` the setup
requires one replica, as for every other case. The kinds outside an `only-`
run read `not part of this run` in both windows. A variant run never sets
`level.shown`.

### Read a receipt

- Check `state`, `stage`, `checks` and `objectives` first. Exit 0 means complete,
  1 means a failed check, missed objective or run error, 3 means interrupted or
  incomplete. Invalid arguments or an existing output path give 2. A running
  file left by an abrupt stop provides no result. Smoke has no objectives.
- Compare `phase` and `tenant` in `raw`. A small tenant runs alone at one
  retrieval per second, then at that rate alongside the busy tenant. Each
  second in the mixed phase offers one slot per small tenant and the rest to
  the busy tenant. Compare the p95 of each neighbor with its own baseline.
  The mixed phase supplies the model-free p95 and p99 objectives. The error
  fraction covers all started load retrievals, including timeouts.
- Each deadline is fixed before waiting. A start at least one interval late
  counts as `not_started`. The driver records `delay_ms` separately from
  request time. `offered` includes these misses. `started` splits into
  `completed`, `refused` (typed 503 `overloaded`), `quota_refused` (typed
  429 `quota-exceeded`), `connection_error`, `failed` and `timed_out`.
  No overload observed leaves the typed-refusal objective unmeasured.
  Goodput divides correct work by elapsed seconds including drain time.
- As in [frozen evaluation](frozen-evaluation.md), keep the raw outcomes,
  canonical JSON hashes and exclusive output. Check `id` by removing it and
  hashing the sorted UTF-8 object with compact separators. The workload file
  hash normalizes CRLF to LF. The dataset hash covers the ordered document
  ordinals, collection slots and content hashes, independent of the run prefix.
  This separate schema adds generator delay, typed outcomes and p99. Nearest
  rank uses correct work only. Below 2, 20 or 100 samples respectively, p50,
  p95 or p99 is null and any dependent objective is `not measured`. This
  receipt cannot substitute for a frozen qualification bundle.
- `overlap` counts completed retrievals intersecting the synchronous rebuild
  request. Freshness runs from the extra upload to finding its passage after
  automated approval. An explicit earlier index must still return identical
  passages. The driver also checks foreign and restricted collection reads,
  revocation, ledger growth and pinned history, and hit provenance. Any failed
  assertion fails the run. `answer.server_and_transport_ms` subtracts stand-in
  processing time from round trip and still includes transport and client
  overhead. It has no objective.
- Match captured request IDs, users and statuses to paged audit reports with
  a ten-second drain allowance per batch. Report reads used for this check
  and responses before capture are excluded. `pre_capture_refusals` counts,
  by slug, the refusals before the audit record: early overload, revoked
  search and minute quota responses without a request ID, and the refusals
  with a request ID of which the audit pages that were read held no record.
  `refusals_without_record` counts the second group alone. A Server that
  puts a request ID on every response has only that group. A refusal with a
  record is an ordinary audited response with its status; a record with
  another status fails the check. One limit: 503 `overloaded` can also come
  from inside a request, after capture. The driver accepts a missing record
  for it as well, so a lost record of exactly this refusal is not found
  here; the Server's own tests cover that. An unusually high
  `refusals_without_record` is the sign to look for.
  Rising dropped or failed-insert
  counters also fail the check. Keep the replica isolated to attribute them.

### Capacity signals still needed

The inventory below distinguishes exposed data from missing measurements.
The Server-only runner uploads documents directly and records Matrix as
`not measured`. The local suite adds the source and reference model checks above.

| Product | Existing observations | Missing or limited |
|---|---|---|
| Server | [Process metrics](#process-metrics-live-per-replica) include `munarium_admission_slots_in_use`, `munarium_admission_shed_total`, `munarium_db_pool_idle`, `munarium_index_build_oldest_pending_seconds`, `munarium_pg_index_build_goodput_chunks_total` when enabled, and `munarium_http_request_duration_seconds`. [Reports](../api/rest.md) include `/v1/reports/budgets` for held and settled tokens. | The suite reads explicit pool checkout waits, evidence and inference admission waits, direct build memory waits and known cache gauges. Implicit checkouts, database I/O and lock waits, hydration, staging and retained bytes remain unmeasured. Recall needs labels. |
| Matrix | [Management reports](../../../matrix/src/munarium-matrix-server/src/management.rs) expose `/v1/reports/queues` (state, count, oldest_age_seconds), `/v1/jobs` (kind, state, attempts, age_seconds), `/v1/reports/sync-runs` (records_read, records_excluded, watermark, refusal), `/v1/reports/refusals` and `/v1/reports/checkpoints` (updated_at, event_position). | Derive active and completed work by kind from job pages and checkpoint age from timestamps. [Source metrics](../../../matrix/docs/guides/technical/matrix-technical-guide.md) count throttles separately and report known pass bytes and document lag. Connection pressure and coverage fraction remain unmeasured. |
| Lens | [Admission](../../../lens/src/admission.rs) bounds running and queued work. [Responses](../../../lens/src/lib.rs) expose stage on `overloaded` and `usage.total_tokens`. [Stage metrics](../../../lens/docs/operations/serving.md) report admission wait, expiry, execution time, batches, items and tokens. | Queue depth, tokenization, model load time, process and device memory and device utilization lack dedicated series. |

# Indexing alignment: lessons from AIRK

**Status: Proposed.** Source review, 3 December 2026. This document recommends
bounded preparation, safe reuse and more precise chunk provenance for Munarium
Server. AIRK optimizes local navigation over a changing workspace; Server builds
governed, versioned evidence for authorized readers. Matching AIRK's architecture
or its indexing speed is not the objective. The maintainer decided the IX-1, IX-2
and IX-3 questions on 3 December 2026; see the
[decisions](implementation-ledger.md#maintainer-decisions-3-december-2026).

## Scope and inspected revisions

| Repository | Inspected revision | Scope |
|---|---|---|
| Munarium, `feat/clearview` | `505adb655cec1390d56567742a79dc63f9c40956` | Server ingestion, extraction, index construction, jobs, publication and retrieval; clean before this document and its index links |
| AIRK, `feat/workbench2` | `d85acaa8f2a3eaf14ac191884242114dad476c1f` | Tracked source and documentation only; clean, inspected read-only |

AIRK links below are pinned to that revision. No AIRK code was copied and no AIRK
build, service or benchmark was run. These findings establish implementation
differences, not comparative throughput or measured gains. Connector coverage,
Matrix materialization and model-runtime qualification are outside this review.

The starting points are the existing [AIRK analysis](airk-analysis.md),
[ClearView plan and decisions](README.md), [implementation ledger](implementation-ledger.md),
[PDF measurements](pdf-isolation-measurements.md), [artifact-damage design](artifact-damage.md),
[Datastore guide](../guides/datastore.md) and
[performance measurement guide](../guides/measuring-performance.md).
Their accepted behavior remains authoritative. This proposal does not reopen
decisions or add a v1.5 release requirement.

## What AIRK indexes now

AIRK's current pipeline differs from the older snapshots in `airk-analysis.md`.
The November performance plan explains why its maintainers removed expensive
integrity structures; its historical timings are AIRK's own reports, not Server
measurements. The current store contract and code establish what survived the
change. [AIRK performance plan](https://github.com/iokaio/airk/blob/d85acaa8f2a3eaf14ac191884242114dad476c1f/docs/indexing/performance-plan.md)
· [Current store contract](https://github.com/iokaio/airk/blob/d85acaa8f2a3eaf14ac191884242114dad476c1f/crates/airk-store/src/index/CONTRACT.md)

1. **Discover, capture and extract.** A scoped scan reads source bytes, hashes
   them and selects an extraction profile. Reuse requests carry the source hash,
   byte length, root, path and profile; a full reindex bypasses reuse. Native code
   and document adapters produce text, locations, facts and diagnostics. Source
   access uses protected, read-only handles. A bounded worker pool processes
   eligible extractions and returns results in source order; admission counts
   both jobs and captured source bytes. PDF parsing has a separate process-wide
   slot and child-process limits. Expired slot waits defer work; interrupted
   waits stop it rather than becoming a successful document outcome.
   [Scan](https://github.com/iokaio/airk/blob/d85acaa8f2a3eaf14ac191884242114dad476c1f/crates/airk-ingest/src/lib.rs)
   · [Source reads](https://github.com/iokaio/airk/blob/d85acaa8f2a3eaf14ac191884242114dad476c1f/crates/airk-ingest/src/source_read.rs)
   · [Ordered pool](https://github.com/iokaio/airk/blob/d85acaa8f2a3eaf14ac191884242114dad476c1f/crates/airk-ingest/src/extraction_pool.rs)
   · [PDF admission](https://github.com/iokaio/airk/blob/d85acaa8f2a3eaf14ac191884242114dad476c1f/crates/airk-ingest/src/pdf_slot.rs)

2. **Partition evidence before embedding.** Citation chunks are exact UTF-8
   partitions, bounded at 8,192 bytes and 160 lines. Hints guide boundaries;
   document page/table/sheet locations must not be crossed. Separate semantic
   units target 256 tokens with bounded context, retaining exact member spans.
   Repeated contextual text contributes to the model input, not duplicate
   citation evidence. Coverage validation rejects a semantic projection that
   does not cover its citation text exactly.
   [Chunk partitioning](https://github.com/iokaio/airk/blob/d85acaa8f2a3eaf14ac191884242114dad476c1f/crates/airk-ingest/src/chunking.rs)
   · [Semantic units](https://github.com/iokaio/airk/blob/d85acaa8f2a3eaf14ac191884242114dad476c1f/crates/airk-retrieval/src/vector_units.rs)

3. **Publish the base pass in bounded batches.** The current indexer retains
   prepared extraction payloads with a batch instead of writing an object per
   source. It flushes by count, captured bytes or elapsed preparation time; the
   byte threshold is 64 MiB, with special handling for an individual large input.
   The next time interval follows the preceding publication cost, bounded to
   2–30 seconds; this is not a publication deadline. Unchanged stored records
   need no rewrite. Each publication updates the current index in a SQLite
   transaction. Lexical evidence becomes readable before semantic enrichment
   finishes. [Current indexing](https://github.com/iokaio/airk/blob/d85acaa8f2a3eaf14ac191884242114dad476c1f/crates/airk-kernel/src/current/indexing.rs)

4. **Fill vectors separately.** Pending work binds both source and extraction
   hashes. The current vector planner deduplicates exact model inputs, reuses
   rows keyed by embedding descriptor and input, and batches misses. The batch
   helper limits inputs to 32 and bounds local inference sessions by worker and
   memory allowances. Vector publication rechecks source state and atomically
   commits units, rows and progress. Failed or yielded uncommitted work remains
   pending. These mechanisms do not establish model quality or platform
   qualification. [Enrichment](https://github.com/iokaio/airk/blob/d85acaa8f2a3eaf14ac191884242114dad476c1f/crates/airk-kernel/src/current/enrichment.rs)
   · [Embedding batches](https://github.com/iokaio/airk/blob/d85acaa8f2a3eaf14ac191884242114dad476c1f/crates/airk-retrieval/src/embedding_batch.rs)

5. **Store and query current state.** `index.sqlite3` holds `meta`, `files`,
   `payloads`, `chunks`, `fts` (contentless FTS5), `selectors`, `handles`,
   `units`, `vector_rows` and `resources`.
   Lexical search matches all normalized terms and ranks by BM25 with a stable
   tie-breaker. A generation file holds flat `f32` vectors, searched by exact
   dot product. Identical inputs can share a vector row. WAL with full synchronous
   durability and a read transaction provide crash-safe publication and a reader
   snapshot. They do not provide retained point-in-time history: format 2 removed
   the change log. Verification checks payload digests, SQLite/FTS integrity,
   relationships and vector headers/extents; the flat vector data has no checksum.
   Incompatible formats are rebuilt rather than migrated. Retired vector files
   can disappear while an older reader still exists.
   [Store guarantees and format-2 decision](https://github.com/iokaio/airk/blob/d85acaa8f2a3eaf14ac191884242114dad476c1f/crates/airk-store/src/index/CONTRACT.md)

6. **Observe changes without calling hints proof.** Directory notifications
   schedule work; bounded observations distinguish disappearance causes and
   computation reuse from identity proof. Freshness metadata is fenced by worker
   identity, expires and does not assert live-source verification. Failures carry
   typed indexing stages rather than classification by private exception text.
   [Watcher](https://github.com/iokaio/airk/blob/d85acaa8f2a3eaf14ac191884242114dad476c1f/crates/airk-kernel/src/source_watch.rs)
   · [Reuse and observations](https://github.com/iokaio/airk/blob/d85acaa8f2a3eaf14ac191884242114dad476c1f/crates/airk-ingest/src/observations.rs)
   · [Freshness cache](https://github.com/iokaio/airk/blob/d85acaa8f2a3eaf14ac191884242114dad476c1f/crates/airk-kernel/src/service_freshness.rs)
   · [Failure stages](https://github.com/iokaio/airk/blob/d85acaa8f2a3eaf14ac191884242114dad476c1f/crates/airk-kernel/src/current/indexing/CONTRACT.md)

## How Munarium indexes today

**Ingest and bind.** Sources are path-addressed per tenant (`{tenant}/{path}`)
and re-ingest overwrites bytes at that path. Ingest computes and records SHA-256
and verifies any declared digest. It resolves explicit or runbook bindings and
checks each collection's access level and compartments before binding. Bulk
ingestion compares its manifest with stored sources to skip unchanged uploads.
Ordinary and direct builds pass fetched bytes to extraction without re-hashing.
`source_sample` checks the fetched digest before extraction.
[Source storage](../../src/munarium-core/src/sources.rs) ·
[Ingestion](../../src/munarium-server/src/ingest_api.rs) ·
[Ingest and sample implementation](../../src/munarium-retrieval-pg/src/lib.rs)

**Extract and chunk.** [The extraction crate](../../src/munarium-extract/src/lib.rs)
handles text, DOCX and PDF, with explicitly configured document-intelligence
escalation in [the retrieval adapter](../../src/munarium-retrieval-pg/src/lib.rs).
Failures and empty extraction are recorded per source; deferred isolated work
has a configurable skip/fail policy. The opt-in
[isolated PDF profile](../../src/munarium-extract/src/isolated/mod.rs) bounds
children, input/output, queue wait and wall time, kills and reaps on cancellation,
and enforces memory/CPU limits on production Linux. Other platforms do not
enforce those OS limits. The frozen defaults are 512 MiB address space, 30 s CPU,
60 s wall, 64 MiB output, two children and 120 s admission wait. The measurement
page's introductory provisional wording is historical; its
[21 November frozen-profile section](pdf-isolation-measurements.md#production-limits-frozen-on-21-november-2026)
and the implementation supersede it. This is adopted R3/B4 work, not a new proposal.

The runtime `CHUNKER_VERSION` is `para@2` and enters recipe identities, manifests
and direct/mirror specs. Retrieval comments and the shape validation message
still describe `para@1`, which remains the shape default. The runtime trims and
packs paragraphs using a byte threshold named `max_chars`,
splitting on UTF-8 boundaries and dropping some original whitespace.
[Runtime chunker](../../src/munarium-retrieval-pg/src/lib.rs) ·
[Shape defaults](../../src/munarium-shapes/src/lib.rs) ·
[Strategy validation](../../src/munarium-shapes/src/validate.rs)

[Provenance mapping](../../src/munarium-retrieval-pg/src/provenance.rs)
therefore records offsets only for exact ordered matches and stops locating
later chunks after an unmatched normalized chunk. It correctly refuses to guess.
PDF page and DOCX paragraph coordinates describe extracted text, not an invented
location in the original binary.

**Build the PostgreSQL index.** The ordinary
[collection builder](../../src/munarium-retrieval-pg/src/collections.rs) selects
sources in source-ID order and reuses an existing recipe version where eligible.
A new version fetches and extracts sources serially inside its insertion
transaction. It computes deterministic 256-dimensional `local-hash@1` vectors
and inserts chunks in batches of 200 through `UNNEST`; it is not one remote model
call or one SQL insert per chunk. Collection partitions have lexical GIN and
vector HNSW indexes, followed by `VACUUM (ANALYZE)` after the transaction.
The older [shape-index path](../../src/munarium-retrieval-pg/src/lib.rs) has a
separate builder and row-wise inserts; collection behavior must not be attributed
to every path. Recipe reuse avoids a whole unchanged build, but a changed
collection's ordinary build does not perform per-source extraction reuse.

**Prepare once for two sinks.** The
[direct PostgreSQL preparation path](../../src/munarium-retrieval-pg/src/direct.rs)
fetches, extracts, chunks and embeds outside the transaction, but accumulates
the prepared chunks and extraction outcomes in memory. Its fenced insertion
transaction commits the logical version. The
[direct coordinator](../../src/munarium-retrieval/src/direct.rs) derives `idx2-`
from the actual build specification and supplies the same prepared work to
Datastore. It does not activate the result. This already avoids duplicate
extraction; its remaining issue is bounded resource use at large collection sizes.

**Build optional semantic vectors.** ClearView IR-2 already creates a separate
[semantic index](../../src/munarium-retrieval-pg/src/semantic.rs), with a space
identity binding the provider configuration, endpoint, model, instructions,
dimensions, normalization and truncation policy. Companion vectors are currently
64–4,096-dimensional. The [coordinator](../../src/munarium-retrieval/src/inference.rs)
reads pending chunks in batches, sends prefixed inputs to the endpoint and writes
validated vectors under the job fence. Completed batches resume without repeating
their calls. [Server inference](../../src/munarium-server/src/inference.rs)
meters calls and controls bindings/enrollment. A semantic job's base phase calls
`build_semantic_index`, then `build_collection_index_with`. For a new version,
the base build extracts and inserts in one long transaction without a job fence
or stop signal. Vector fill writes no R9 progress between batches. The semantic
job lifecycle follow-up in IX-1 covers these gaps.
Semantic retrieval uses an exact PostgreSQL scan; Datastore semantic serving is
currently refused. [IR-0–IR-4 status](implementation-ledger.md#phase-6--inference-integration)

**Seal, verify and serve derived artifacts.** A
[mirror export](../../src/munarium-retrieval-pg/src/export.rs) keyset-pages the
exact committed chunks and vectors; it never reruns extraction or inference.
[Datastore](../../src/munarium-datastore/src/lib.rs) consumes prepared chunks,
using [Tantivy lexical indexing](../../src/munarium-datastore/src/lexical.rs),
[exact vectors](../../src/munarium-datastore/src/vector.rs) or the optional
[DiskANN adapter](../../src/munarium-datastore/src/vector_diskann.rs).
[Publication](../../src/munarium-retrieval/src/mirror.rs) seals components,
publishes the manifest last and verifies before binding. L2 holds durable
artifacts; [L1 hydration](../../src/munarium-datastore/src/hydrate.rs) verifies
local copies and [L0](../../src/munarium-retrieval/src/executor.rs) retains open
shards. Cache keys include tenant and logical/physical identities; a hash is
never authority. Artifact damage still requires the existing local isolation,
fleet block and verified repair protocol, including release fencing.
[Damage status](implementation-ledger.md#phase-8--durable-artifact-damage-and-repair)

**Coordinate and approve.** [Runbooks](../../src/munarium-server/src/runbooks_api.rs)
execute ordered steps under a per-run advisory lock and preserve explicit
verification, approval and activation boundaries. Ordinary collection verification
currently checks nonzero chunks and returns a lexical self-probe count; it is
not a held-out retrieval-quality or exhaustive extraction-coverage test.
Datastore verification and promotion are separate from logical activation.
[Durable jobs](../../src/munarium-server/src/datastore_jobs.rs) support direct,
mirror rebuild, backfill and semantic work. The
[job store](../../src/munarium-store-pg/src/jobs.rs) fences claims and writes by
attempt generation, retires exhausted claims, and supports opt-in tenant fairness.
Cancellation revokes new writes but must reconcile already-authorized publication
intents. Progress and per-version outcomes remain tenant-scoped. Multiple builders
can claim independent jobs; they do not automatically parallelize one collection
or replace ordinary runbook execution. [Job operations and drain rules](../guides/datastore.md)

**Retrieval consequences.** Candidate selection, rank fusion, visibility and
version pins remain part of correctness. Adding a version to a shared HNSW
partition can change approximate candidates for another version; this was
observed in ClearView qualification. The current
[collection search](../../src/munarium-retrieval-pg/src/collections.rs) uses an
exact, deterministically tied hash-vector scan for pinned/restored reads.
[The dated implementation record](implementation-ledger.md#21-november-2026-implementation)
records the correction. Datastore serving refuses a missing or invalid selected
artifact instead of silently switching engines. Faster construction cannot
justify changing either behavior.

## Comparison by dimension

The source links in the two pipeline sections support the corresponding rows.
“Stronger” means stronger for Server's governed-memory purpose, not a universal
ranking of the products.

| Dimension | AIRK | Munarium Server | Why they differ; assessment |
|---|---|---|---|
| Input and change detection | Live workspace scan, hashes, notifications and extraction-profile reuse | Authorized ingestion, tenant/path storage overwritten on re-ingest, SHA-256 recorded and checked at ingest, manifest upload diff and version recipes | A changing workspace benefits from incremental work. **AIRK lesson applicable:** reuse computation after authoritative source capture. |
| Extraction scheduling | Bounded ordered workers; separate PDF slot | Serial source loops; opt-in bounded PDF children already implemented | Server also shares capacity with tenants and serving. **AIRK lesson applicable:** bounded preparation under R4/R6/R7, not unrestricted parallelism. |
| Chunking and coordinates | Exact citation spans, separate semantic units | Paragraph packing and conservative post-hoc exact-span mapping | Server needs accurate document evidence beyond code navigation. **AIRK lesson applicable:** preserve spans at construction. |
| Embeddings and cache | Local model sessions, exact-input deduplication and vector-row reuse | Local hash default; optional metered endpoint batches and resumable companion rows | Provider/runtime ownership differs. **AIRK lesson applicable:** deduplication and bounded requests; local runtime pooling is **not applicable** here. |
| Lexical/vector structures | Current SQLite FTS5/BM25 and flat exact vectors | PostgreSQL GIN/HNSW/exact semantic scan; immutable Tantivy and flat/DiskANN artifacts | Server serves retained versions across replicas. Wholesale engine replacement is **not applicable**; exact-vector oracles already exist. |
| Publication and history | Progressive current-state replacement; reader transaction snapshots; no change log | Inert candidates, versioned runbooks/shapes, verification/approval, retained pins and append-only ledger | Reproducing governed decisions is essential. **Munarium stronger** for that purpose. |
| Integrity and caches | Crash-safe store; payload hashes; no vector-data checksum or tamper-evident index | Component digests, verified hydration, tenant-keyed caches and durable damage handling | Remote durable storage and fleet readers need stronger trust. **Munarium stronger**; reducing checks is **not applicable**. |
| Failures and cancellation | Typed stages, deferred extraction, pending semantic work, bounded checkpoints | Classified job failures, generation fences, cooperative cancellation, uncertain-outcome reconciliation | AIRK's observability lesson is already adopted in R4–R6/R9. **Munarium stronger** for distributed authority. |
| Scheduling | Local project/work allowances and publication batches | Durable cross-tenant queue, optional fair turns, per-plane control reserve | Local file locks cannot coordinate replicas. **AIRK lesson applicable**, already adopted in R7/R8; tune from Server evidence. |
| Quality controls | Exact span coverage, row/FTS checks and separate semantic readiness | Self-probe, artifact probes, inference coverage, shadow comparisons and I3 evaluation | Runtime integrity and retrieval relevance answer different questions. **AIRK lesson applicable:** strengthen coverage witnesses without calling them semantic proof. |
| Read authority and replay | Local workspace trust and current-source freshness | Tenant/capability/level/compartment checks, provenance, ledger `as_of_seq` and index pins | A local navigation trust model is **not applicable**; **Munarium stronger** for governed multi-user evidence. |

## Recommendations and acceptance plans

All benefits below are hypotheses to test. Preserve the
[architecture invariants](../../../AGENTS.md#architecture-and-data-invariants):
tenant isolation, capability attenuation, compartments/access levels, per-user
audit, write-path governance, append-only corrections/disputes, `as_of_seq`,
provenance, approved index pins and runbook/shape versions. Index optimizations
must not write ledger facts or silently activate a candidate. `munarium-core`
stays independent of database, HTTP and provider implementations; Datastore
continues to accept prepared chunks rather than owning extraction or inference.

### IX-0 (P0) — Establish a stage and coverage baseline

**Lesson and benefit.** AIRK's performance plan separated parser, publication
and inference costs and corrected its initial speed estimate after measuring
storage. Extend the existing performance guide's instrumentation candidate.
**Speed:** no immediate gain claimed; identify whether extraction, transaction
duration, inserts, sealing or endpoint calls dominate. **Accuracy:** expose lost
source coverage and prevent a quick partial build from being scored as success.

**Plan and ownership.** In Munarium, instrument the ordinary/shape builders in
[collections.rs](../../src/munarium-retrieval-pg/src/collections.rs) and
[lib.rs](../../src/munarium-retrieval-pg/src/lib.rs), the direct preparation path,
[inference coordinator](../../src/munarium-retrieval/src/inference.rs),
[build metrics](../../src/munarium-retrieval/src/build_metrics.rs) and
[Server metrics](../../src/munarium-server/src/metrics.rs). Record bounded phase
timings and counters and [document a repeatable comparison](../guides/measuring-performance.md#5-design-a-repeatable-performance-experiment).
Use raw per-build phase durations from job records or private logs for tail
analysis. The shared histogram's highest finite `BUCKETS` boundary is 30 seconds.
[Performance measurement guide](../guides/measuring-performance.md#timing-boundaries-and-histogram-limits)

Use the [I3 frozen-evaluation runner](../../../scripts/i3_eval.py), built on
[`scripts/frozen_eval.py`](../../../scripts/frozen_eval.py), for relevance and
rollback.

**Measure and accept.** Freeze corpus hashes, source mix, runbook/shape versions,
profiles, hardware, image revision and targets before each run. Cover full builds,
unchanged rebuilds, one-source changes, duplicates, long Unicode paragraphs,
malformed/empty/scanned PDFs, cold/warm artifacts and mixed query/build traffic.
Report source bytes, sources/chunks per second, queue and machine time, human
approval time separately, RSS/staging/WAL growth, provider requests/tokens, and
p95 query latency. Every intended source must reconcile to a recorded outcome;
failed/deferred/cancelled work is not goodput. Quality measures are held-out
recall/nDCG, exact citation locations, extraction coverage and pinned replay.
Accept instrumentation only when totals reconcile and its measured overhead
stays within a predeclared bound.

**Compatibility, tests and risk.** Initially add only bounded metric families
and private diagnostic records: no wire or migration change. No source text,
paths, tenant IDs or unbounded labels in metrics. Test phase attribution,
failure/cancel accounting and count reconciliation. Extend existing metric tests
and docs checks; historical metrics retain their meanings. The risk is optimizing
a phase while moving work outside its timer, so the acceptance boundary remains
arrival through verified, approved, searchable evidence.

### IX-1 (P1) — Bound preparation memory and parallelize only admitted work

**Lesson and benefit.** AIRK separates bounded preparation from ordered
publication. This refines the existing
[staged-preparation candidate](../guides/measuring-performance.md#10-where-improvement-may-be-valuable),
not R3 itself. **Speed:** overlap independent source waits and extraction while
shortening database occupancy. **Accuracy:** no intended content change; avoid
resource exhaustion silently reducing source coverage.

**Plan and ownership.** Deliver the direct-build work in two slices.

1. **Bound extraction and PostgreSQL commit.** Add count and byte admission,
   ordered output and a bounded spool to [PostgreSQL direct builds](../../src/munarium-retrieval-pg/src/direct.rs).
   Remove duplicate in-memory copies of extracted text and prepared chunks and
   stream batches into the fenced commit. Keep the source inventory and hashes
   fixed for each attempt. Before extraction, verify that `sha256(fetched bytes)`
   equals the snapshotted `content_hash`. A mismatch must fail or retry that source
   without recording mixed provenance or populating a cache.
2. **Bound Datastore construction.** Pass the spooled records through the
   [direct coordinator](../../src/munarium-retrieval/src/direct.rs) and
   [`direct_index`](../../src/munarium-retrieval/src/mirror.rs) without copying the
   whole build into a second buffer. Bound the memory used by
   [`ShardWriter`](../../src/munarium-datastore/src/shard.rs), which currently
   holds all records, vectors and the seen-set until `seal`.

After direct-path equivalence, the ordinary collection path can adopt the
preparation primitive while preserving runbook identity and lifecycle contracts.
The **semantic job lifecycle follow-up** will adapt the bounded base build to
semantic jobs with fencing and cooperative stops, and record R9 progress across
extraction and vector fill. Add a vector-fill `ProgressPhase` spelling alongside
`extracting`, `versions`, `sealing`, `publishing` and `uploading`. Define how both
phases contribute to the unit count and total because `BuildJobs::record_progress`
keeps one non-decreasing `progress_units_done` per claim. Keep the API and U12
console aligned on phase names, units and totals. The existing `TEXT`
`progress_phase` column needs no migration.
[Progress implementation](../../src/munarium-store-pg/src/jobs.rs) ·
[Migration 0046](../../src/munarium-store-pg/migrations/0046_build_job_progress_events.sql)

Keep PDF admission inside its existing cap. Charge source buffers, extracted
text, queued output and spool use; a count-only semaphore is insufficient.
Retain R4 claim checks before every shared write, R6 stop propagation and R7
control capacity. Ordered consumption must handle a slow first source without
an unbounded completed-results queue. A cancelled or stale attempt cannot publish
its spool; only an existing immutable publication intent can finish under R6.

Use protected, attempt-owned, non-serving staging with disk limits. Reclaim
orphaned spools at builder startup after confirming no live attempt owns them.
Process death can leave temporary directories behind.
[Datastore scratch cleanup](../guides/datastore.md#linux-artifact-and-scratch-permissions) ·
[Earlier staging free-space follow-up](airk-analysis.md#6-do-not-borrow)

**Compatibility and measurement.** Use an internal staging format and
execution-only knobs. Map spool quota or disk exhaustion to the existing
[`storage_error` job failure code](../api/errors.md#job-failure-storage_error).
Both direct-build slices require no wire change or database migration. Keep
current IDs for byte-equivalent results, defaults and activation semantics.
Measure phase times, transaction duration, peak RSS, staging peak and foreground
p95 against the serial baseline, including one very large source. Spooling adds
I/O and privacy exposure; content stays in protected attempt storage and never
enters logs or public fixtures.

**Tests and acceptance.** Extend
[collection integration](../../src/munarium-retrieval-pg/tests/collections_integration.rs),
[export integration](../../src/munarium-retrieval-pg/tests/export_integration.rs),
[publication fencing](../../src/munarium-store-pg/tests/publication_fencing.rs)
and [isolated PDF tests](../../src/munarium-extract/src/isolated/tests.rs).
Inject out-of-order completion, source replacement, spool or disk exhaustion,
child failure, cancellation, claim reclaim and a crash followed by startup
cleanup. Check that exhaustion reports `storage_error` and startup reclaims only
orphaned spools. For both slices, require identical ordered chunks, vectors,
provenance and build identity for execution-only changes, with no stale writes or early
activation. The PostgreSQL slice must bound preparation and commit memory.
The Datastore slice must demonstrate bounded end-to-end direct-build peak memory
and staging use, including `seal`. Require a measured throughput or resource
improvement within the agreed mixed-traffic limit. Document knobs and cleanup
in the Datastore guide.

### IX-2 (P1) — Reuse successful derived work under a complete recipe identity

**Lesson and benefit.** AIRK reuses extraction by content/profile and vectors by
exact input/descriptor. **Speed:** avoid parsing unchanged sources when one
source changes, especially expensive PDFs. **Accuracy:** no intended relevance
change; recipe invalidation prevents obsolete extraction from masquerading as
current evidence. Upload deduplication, whole-version reuse and mirror exports
already exist and are not proposals here.

**Plan and ownership.** First characterize identity inputs in
[ordinary builds](../../src/munarium-retrieval-pg/src/collections.rs),
[direct specifications](../../src/munarium-retrieval/src/direct.rs) and
[semantic spaces](../../src/munarium-retrieval-pg/src/semantic.rs).
Test every output-affecting parameter, including media type, extractor/limits,
OCR policy, chunker settings and effective `max_chars`. The ordinary manifest
records `max_chars`, and the recipe identity omits it. Direct chunker parameters
are empty. Direct and semantic jobs accept `params.max_chars` (default 400).
Runbook builds use the shape's `max_chars` (default 2000). A new recipe must bind
the effective `max_chars` directly. Test for identity collisions before using an
existing recipe as a cache key.
[Direct jobs](../../src/munarium-server/src/datastore_jobs.rs) ·
[Semantic jobs](../../src/munarium-server/src/inference.rs) ·
[Runbook builds](../../src/munarium-server/src/runbooks_api.rs)

Then add tenant-scoped extraction reuse to the PostgreSQL adapter, with an
additive cache table/migration under
[migrations](../../src/munarium-store-pg/migrations/) if durable reuse
is justified. On a miss, verify that `sha256(fetched bytes)` equals the snapshotted
`content_hash` before extraction or cache population. A mismatch must fail or
retry that source without recording mixed provenance or populating the cache.
Bind text and coordinates to the verified hash and complete extraction
descriptor. Key chunks and vectors by their own complete recipes. Rebind source
IDs, paths and authorization in the new version and start within one tenant and
collection. Cache successful outcomes only.

Before returning a hit, check `source_retention` by `source_id` and scope. Denial
and erasure key on `(tenant_id, source_id)` even when sources share a content
hash. `cleanup_one` currently deletes only `source_blobs`. Deny-and-erase must
also purge cached text and vectors.
[Retention enforcement](../../src/munarium-store-pg/src/source_retention.rs)

**Compatibility and risk.** Cache misses use the current build path. Old indexes
and recipe IDs remain readable; any correction to identity derivation needs a
new versioned recipe, compatibility fixtures and explicit enrollment, never an
in-place rewrite. No new API is needed initially. New persisted metadata is
additive and bounded; cache eviction cannot remove source evidence or a pinned
artifact. Cross-tenant deduplication and model-output regeneration as a digest
check remain excluded, consistent with [the prior rejection](airk-analysis.md#6-do-not-borrow).

**Tests, measures and acceptance.** Extend collection/extraction tests and
the retained-version/export fixtures. Compare cold, warm, one-change and
duplicate-source builds; measure parser calls, bytes read, cache bytes, build
time and hit/miss reasons. Change each recipe input independently and require a
miss/new identity as appropriate. Test corruption, tenant/collection boundaries,
withdrawal (blocked hits and erased derivatives), concurrent population and
cancellation. Cached and uncached builds must produce equivalent chunks,
outcomes and exact locations while preserving disputes, pins and approval
gates. Accept only after the identity matrix passes
and reduced computation outweighs cache I/O. Document keys, invalidation and
retention in the Datastore and performance guides.

### IX-3 (P1) — Construct chunks with exact spans and verify coverage

**Lesson and benefit.** AIRK keeps citation partitions independent of semantic
input assembly. **Accuracy:** eliminate avoidable unknown locations caused by
paragraph normalization, protect page/paragraph boundaries and measure whether
boundary-aware chunks improve retrieval. **Speed:** computing spans during
chunking may avoid repeated text searches, but a larger chunk count could
increase embedding/storage cost; measure both.

**Plan and ownership.** Introduce an opt-in, versioned chunker in
[the PostgreSQL retrieval crate](../../src/munarium-retrieval-pg/src/lib.rs)
that returns text with exact byte/scalar spans and extraction coordinates.
Use the coordinates the extractor provides. Produce chunks and locations in one
pass in the [ordinary collection build](../../src/munarium-retrieval-pg/src/collections.rs),
the [shape-index `build_index`](../../src/munarium-retrieval-pg/src/lib.rs) and
the [direct build](../../src/munarium-retrieval-pg/src/direct.rs). The direct build
chunks each source three times. It calls `provenance::locations`, then
`chunk_text`, and retains the full extracted text for `record_chunk_provenance`
at commit.
[Export](../../src/munarium-retrieval-pg/src/export.rs) already reads persisted
`chunk_provenance.metadata` and only needs to preserve the new fields.
[Provenance implementation](../../src/munarium-retrieval-pg/src/provenance.rs) ·
[Citation-granularity proposal](competitive-alignment.md#3-citations-preserve-exact-spans-and-cells)

Preserve the current `para@2` output and IDs and the shapes' existing `para@1`
default and `chunking.strategy-inert` validation for legacy builds. Wire opt-in
selection through [shape definitions](../../src/munarium-shapes/src/lib.rs),
[shape validation](../../src/munarium-shapes/src/validate.rs), and the
[runbook](../../src/munarium-server/src/runbooks_api.rs),
[direct job](../../src/munarium-server/src/datastore_jobs.rs) and
[semantic job](../../src/munarium-server/src/inference.rs) build entry points.

Store immutable per-version source outcomes in an additive table or a version
manifest field. PostgreSQL's build outcome status lives in mutable
`sources.extraction_status`, which re-ingest resets. `verify_collection_index`
reads only `collection_chunks`. Direct Datastore specs already carry outcomes.
Check that every intended source has a versioned outcome, chunk spans are valid
and ordered, and every indexed byte belongs to the declared extracted
representation. Document intentionally excluded separators. Add these checks
alongside existing self-probes, artifact verification and human approval.
[Ingest reset](../../src/munarium-retrieval-pg/src/lib.rs) ·
[Collection verification](../../src/munarium-retrieval-pg/src/collections.rs) ·
[Direct Datastore spec](../../src/munarium-retrieval/src/direct.rs)

Consider separate embedding and citation units in a later experiment if
tokenizer-boundary or truncation evidence justifies the mapping. Keep IR-5
answer-context packing deferred.

**Compatibility and risk.** A new chunker changes text/IDs and requires a new
recipe, runbook/shape version and explicitly approved index. Prefer the existing
optional hit metadata for locations, preserving absent/unknown values on older
indexes. If typed spans or verification fields cross REST/gRPC, define additive
API/proto fields through their owners, regenerate SDKs and keep omission fixtures.
Any persisted provenance extension uses an additive migration; Datastore record
changes require version/capability checks and the contract publisher process.
Never hand-edit vendored contracts. Main risks are changed ranking, mistaken
coordinate units and increased chunk counts.

**Tests, measures and acceptance.** Extend provenance and extraction unit tests,
collection/export integration and
[Datastore round trips](../../src/munarium-datastore/tests/round_trip.rs).
Include CRLF, non-ASCII text, repeated passages, trimmed whitespace, long
paragraphs, page boundaries and malformed extraction. Require exact location
reconstruction for every location asserted, explicit unknowns otherwise, zero
cross-source citations and byte-identical legacy output. Freeze held-out
recall/nDCG and citation targets before comparing profiles with I3; better
location coverage alone does not prove better ranking. Update the extraction,
provenance and performance documentation before enrollment.

### IX-4 (P2) — Deduplicate and size semantic batches within the existing endpoint path

**Lesson and benefit.** AIRK groups exact embedding inputs and accounts for
worker memory before inference. **Speed:** fewer repeated endpoint inputs and
bounded request sizes; gains depend on corpus repetition and endpoint capacity.
**Accuracy:** preserve the selected embedding space and citation membership;
do not trade truncation or a different model for a faster build.

**Plan and ownership.** Extend the existing IR-2
[fill loop](../../src/munarium-retrieval/src/inference.rs) with within-batch
deduplication of exact prefixed inputs and a bounded mapping back to every chunk.
Measure count and byte/token limits before considering concurrent requests.
Keep endpoint validation and metering in
[Server inference](../../src/munarium-server/src/inference.rs); local session
pools and GPU/model execution belong to Lens, not Server. Cross-build vector
reuse can follow IX-2, keyed by tenant, eligible scope, full space identity and
input digest. Apply IX-2's source-ID and scope retention check before each hit
and purge derived vectors on deny-and-erase. Resume still checks companion
coverage and every write remains fenced. A successful endpoint call after
cancellation may consume budget but cannot authorize a stale write.

**Compatibility, tests and acceptance.** First phase needs no wire or migration
change and defaults to the existing serial request policy. A durable vector
cache would need an additive migration and retention rules. Extend
[inference tests](../../src/munarium-server/src/inference_tests.rs) and semantic
storage tests with duplicate inputs, reordered/malformed replies, wrong dimensions,
non-finite values, timeouts, changed prefixes/models, cancel and reclaim.
Preserve the endpoint's response validation, input ordering and complete coverage
requirement. Compare actual provider calls/tokens, vectors/s, RSS, retry cost and
foreground p95, keeping cache hits separate from executed work. Require identical
deterministic-stub vectors and chunk associations; for real models, use I3's
repeatability and quality thresholds rather than demanding bit-identical fresh
inference. Document limits and accounting in
[inference endpoints](../guides/inference-endpoints.md). Qualification must remain
within I2's tenant budget and I3's approved profile.

### IX-5 (P2) — Remove repeated preparation only where profiling proves it redundant

**Lesson and benefit.** AIRK found repeated payload serialization and verification
in its old publication path. Its response included removing guarantees Server
must keep. **Speed:** investigate repeated CPU work within one trusted attempt;
do not assume AIRK's old bottleneck exists here. **Accuracy:** no change intended;
preserve every check at a storage or authority boundary.

**Plan and ownership.** Use IX-0 traces in
[mirror publication](../../src/munarium-retrieval/src/mirror.rs),
[export](../../src/munarium-retrieval-pg/src/export.rs),
[Datastore shards](../../src/munarium-datastore/src/shard.rs) and
[verification](../../src/munarium-datastore/src/verify.rs).
If repeated canonicalization dominates, carry bounded immutable prepared records
or digests within that attempt. Keep independent checks on durable read-back,
hydration, open and repair; an in-memory cached digest cannot authenticate bytes
fetched later. Existing mirror export and L0/L1 caching already remove major
duplicate work and must not be proposed again.

**Compatibility, tests and acceptance.** Execution-only reuse should require no
wire, format or migration change. Preserve canonical bytes, logical/physical
IDs and old reader compatibility. Extend
[contract vectors](../../src/munarium-datastore/tests/contract_vectors.rs),
round trips, publication fencing and
[artifact-damage tests](../../src/munarium-server/src/artifact_damage_tests.rs).
Inject component substitution, truncated writes, lost acknowledgments and stale
claims. Require unchanged rejection behavior and canonical output, plus an
isolated measured reduction in CPU/I/O without increased peak memory beyond its
budget. If the profile shows no material redundant work, close this candidate
without implementation. Record results in the existing performance guide.

### Common gates for implementation

These are future acceptance gates, not checks run by this documentation review.
For each slice use the [validation guide](../guides/validation.md) and actual
[Server CI entry points](../../../.github/workflows/server-ci.yml): focused unit
tests plus PostgreSQL integration where persistence/fences change, formatting,
Clippy, boundary and additive-migration checks, and relevant conformance tests.
Run `python tools/gate_catalog.py runner.regression catalog.regression catalog.equivalence format`
from `server/` before pushing source/build/CI changes. Do not replace the runner
checks with package tests or regenerate a CI baseline to suppress a failure.

Register every new table or column in the [retention inventory](../ops/retention-inventory.md).
Require [`python server/tools/check_retention_inventory.py`](../../tools/check_retention_inventory.py)
to pass from the repository root. Test cache denial and erasure through the
retention path.

Any API change needs REST, typed gRPC, native bridge and affected SDK parity,
old/default serialization and unknown-field fixtures. Shared semantic or artifact
contract changes need a recorded owner decision, published candidate and
re-vendoring; preserve existing goldens. Every optimization needs negative controls
for tenant/scope leakage, capability attenuation, access levels/compartments,
stale claims, corruption and unauthorized activation, plus pinned reads after
supersession and a companion-index build. A zero-test selection, unavailable
database or missing qualification environment is not a pass.

## Patterns explicitly rejected

| AIRK pattern or tempting shortcut | Decision for Server |
|---|---|
| Current-state overwrite and removal of history | Reject. A read-transaction snapshot does not replace ledger `as_of_seq`, retained approved indexes, corrections or disputes. Already rejected in [the earlier analysis](airk-analysis.md#6-do-not-borrow). |
| Removing integrity structures and accepting unchecked vector data | Reject. Preserve component hashes, verification-before-binding, damage isolation and fleet release fences. AIRK's crash-safety contract is deliberately narrower. |
| Progressive publication becoming immediately searchable | Reject for a candidate Server index. Preparation may be incremental and resumable, but incomplete/unapproved evidence must not replace the approved version or be represented as complete. IR-2 already separates build from enrollment. |
| Rebuilding incompatible formats by discarding the old index | Reject as an upgrade strategy. Migrations stay additive; historical pins and approved rollback versions stay governed by their retention contracts. |
| Local file locks or loopback trust as authority | Reject. PostgreSQL claim generations and tenant/capability checks coordinate replicas; local reachability grants nothing. This repeats an existing rejection, not an open choice. |
| Faster indexing by lifting PDF limits, accepting deferral as success, truncating model input or skipping approval | Reject. It changes coverage or trust instead of reducing equivalent work. Preserve the frozen B4 profile and explicit failure/coverage accounting. |
| Replacing every vector engine with a flat scan | Reject as a blanket recommendation. Server already has exact-vector oracles and exact pinned/semantic reads; select engines using the existing recall/latency qualification. |
| Bundled local inference or copying AIRK's code-specific fact graph into the indexer | Not applicable to this plan. Lens owns inference execution; Server's governed-memory purpose does not require reproducing a coding-navigation product. IR-6 and bundled models remain deferred. |

## Sequencing and existing decisions

1. **Keep adopted ClearView work.** R3/B4, R4–R6, R7/B3, R8/B1 and R9/B2 are
   implemented on this branch, with qualification limits in the
   [ledger](implementation-ledger.md). R10/ART1/ART2 has local implementation
   and outstanding fleet evidence. Neither the older analysis's baseline prose
   nor an incomplete receipt means the mechanism is absent.
2. **Start with IX-0 and IX-2 identity characterization.** They can inform existing
   Phase 3/4 measurements and Phase 6 I3 qualification. Keep the distinction
   between documented local evidence and exact-candidate release receipts.
3. **Stage IX-1 through IX-3 behind the existing fences.** IX-1 depends on
   Phase 1 authority and Phase 4 cancellation/progress. IX-2 depends on a
   complete recipe and retention rules. IX-3 needs separate quality evidence
   and approval for its opt-in profile. Freeze a new evaluation manifest and
   preserve the current I3 candidate.
4. **Consider IX-4 and IX-5 when profiles justify them.** IX-4 extends IR-2
   within the existing endpoint, semantic storage and search paths. Retain the
   approved embedding-only I3 candidate, rollback checks and deferred IR-5/IR-6
   boundary.
5. **Preserve the release critical path.** The
   [decision register](README.md#decision-register) and
   [open items](README.md#open-items) still own contract exports, B2 retention
   sizing, B3 admission sizing, I2 shadow budgets, I3 held-out quality/capacity,
   ART fleet receipts and qualification environments. These proposals are
   follow-up candidates unless maintainers explicitly schedule them into v1.5;
   they do not replace any existing acceptance criterion.

This document authorizes no implementation, release, paid resources, cluster or
Azure run. Existing [Stage 1 authorization](../../../AGENTS.md#stage-1-development-authorization)
remains scoped to its packet and does not expand through this comparison.
Qualification environment owners, availability, cost authority and expiry must
be recorded before scheduling. The current plan defers cluster qualification to
the maintainer's workstation; local documentation checks do not establish it.

## Open questions for maintainers

- Which measured need should drive sequencing among IX-1 (transaction occupancy
  or direct-build memory), IX-2 (unchanged-source extraction cost) and IX-3
  (missing citation locations)?
- Should a bounded spool initially be opt-in for direct jobs only, and what
  per-job/per-tenant disk and memory allowances fit the target deployment?
- Which IX-2 recipe version should bind effective `max_chars` directly, along
  with the other chunker settings, while preserving historical IDs?
- What retention and encryption policy should govern reusable extracted text?
  Should IX-2 allow reuse across collections within a tenant when their access
  levels and compartments are compatible? Each collection carries its own
  access settings. [Collection binding checks](../../src/munarium-server/src/ingest_api.rs)
- What minimum extraction and exact-location coverage should block verification,
  versus require an explicit operator acknowledgment of an incomplete corpus?
  This changes policy and needs a decision before implementation.
- Which new chunking profile and held-out document families justify promotion,
  and what resource/quality regression bounds apply? Keep I3's existing frozen
  thresholds for its existing candidate.
- Should any follow-up enter v1.5, or should all content/identity changes wait
  until the current ClearView qualification is complete?

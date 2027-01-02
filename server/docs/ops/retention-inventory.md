# Retention inventory and removal modes

Server preserves soft removal and historical evidence. Excluding a source from
current retrieval does not erase its original bytes, immutable citations, copied
answers, audit records, exports or backups. Explicit [source retention](source-retention.md)
adds durable denial and optional cleanup of PostgreSQL original bytes and
linked extraction cache entries. Backups and other independent copies follow
their own retention policies.

The machine-readable [inventory](../../retention/inventory.json) identifies every
table and column declared by Server migrations, including JSON payloads, and
every declared artifact family. Each entry names its owner, content, origin files
and a policy. The referenced policy declares read behavior, cleanup, holds,
restore handling and coverage for **each of the five modes** below. Fields such
as `coverage: Gap: ...` describe missing assurance, not successful tests.

| Mode | Current scope | What the mode does not establish |
|---|---|---|
| Retrieval exclusion | Eligible current retrieval can stop selecting content; rebuilding selects the current source bytes | Removal of historical citations, other collections' versions or originals |
| Access revocation | Current endpoint authority restricts the caller; see the [authority audit](../security/authority-audit.md) for exact paths and session snapshot limits | Recall of delivered answers, exported files or provider copies |
| Logical removal | Source denial also governs bound scopes, pins, rebuilds and public session copies; existing lifecycle states retain their scope | Cascading removal of independent audit copies |
| Physical erasure | PostgreSQL source-original cleanup, evidence-byte purge and separately authorized operator procedures have narrow scopes | All-copy deletion, cloud object erasure or operational restore qualification |
| Protected retention | Append-only provenance, source-original holds and separate evidence legal holds preserve their declared surfaces | A general regulatory retention API or uniform duration |

## Surfaces and retained content

Guarded command recovery adds durable tenant activation and command claims.
Completed claims follow the existing receipt TTL; unresolved claims and activation
records never expire automatically. Claims can retain a response payload after
completion. Restore must reconcile these records before command writers start;
see [command recovery](command-recovery.md). These records do not authorize
source erasure or removal of ledger history.

The JSON inventory is exhaustive for migration columns; this table groups those
entries and artifact families so operators can trace where content can remain.
Identifiers, filenames, hashes, labels and operational metadata are included even
when a surface has no raw source text. JSON payload notes are deliberate review
points: adding another key to an existing JSON document does not add a SQL column.

| Surface | Ownership and retained content | Current cleanup/read implications |
|---|---|---|
| Sources and `source_blobs` | Tenant source owner and every bound collection; original bytes, logical paths, hashes and extraction metadata | Shared sources survive collection/runbook removal. Backend versions and backups are independent copies |
| Binding origins and build exclusions | Tenant collection and database backup owners. Binding origins record whether a source was explicitly bound or selected by a matcher. Version manifests retain each excluded source ID and path. | Rebuilds exclude denied matcher paths while preserving ownership bindings for cleanup. Affected historical versions remain unavailable. [Source retention](source-retention.md#read-and-rebuild-behavior) |
| `extraction_cache` and `extraction_cache_sources` | Tenant and collection owners. Verified content and descriptor digests, extracted text, coordinates and source links | PostgreSQL source-blob at-rest policy applies. Hits check source and collection denial. Deny-and-erase deletes linked entries in the original cleanup transaction, including earlier revisions. Eligible revisions can add up to 144 MiB per entry (17 MiB before adoption), plus database overhead, with no total size limit. [Choose extraction cache sizes](../guides/datastore.md#choose-extraction-cache-sizes). Operators can prune stale entries and their links while retaining originals and pinned artifacts. Automatic eviction is follow-up work. [Prune the extraction cache](../guides/datastore.md#prune-the-extraction-cache) |
| Collection and legacy chunks | Collection/shape owner; text, tsvector, embeddings, GIN/HNSW indexes, numeric/lexical summaries, chunk provenance and semantic index vectors (`semantic_chunk_vectors` and `semantic_chunk_vectors_any`) | `retireOld` can reclaim selected inactive PostgreSQL chunk data and semantic vectors while retaining manifests; it keeps the semantic and prior approved index an inference binding names. It does not erase datastore copies or source bytes |
| Manifests, catalog and build jobs | Tenant/scope and datastore operator; source sets/paths, build settings, probe queries, attribution, bindings and strict execution references | Active-pointer changes select current search. Catalog history, pending/retried jobs and retained originals can still support historical reads or rebuilds |
| Exact-span source outcomes (`index_source_outcomes`) | Tenant index owner. The pinned source path and hash, extraction status and method, extracted-text digest, span digest and coverage counts survive re-ingest | The rows follow the index version's lifetime. Retirement can remove chunk data while retaining the outcome. Coverage reads apply current source-denial and scope checks. |
| Datastore components and archives | Tenant/scope and object-store operator; immutable records, lexical indexes, embeddings, filters, range maps and sidecars | Historical citation text deliberately survives original-source changes. `ArtifactStore` has no delete operation |
| L0, L1 and build staging | Process/node operator; open/mapped shards, hydrated files, quarantine/residue and build intermediates | Handle/size eviction and failed-attempt cleanup are local resource policies. They do not establish content erasure across nodes or L2 |
| Vocabulary | Tenant/collection owner; authored/generated terms, generation inputs, number of documents and digests of the sampled ones, and revision stamps; provider copies of samples | Regeneration replaces the JSON and derived `vocabulary_phrases` rows. Document changes, retention cutover, retirement and vocabulary deletion clear prior phrase rows. Query clients receive revision stamps for cache invalidation. Older backups and client or provider copies remain |
| Checked answers | Requesting caller plus independent audit/copy owners; validated answer text, quotes, citations and evidence | Server has no dedicated persisted checked-answer cache/table. Captured interactions, session completions and client caches can retain copies |
| [Certified answers](../guides/certified-answers.md) | Tenant data and audit owners. The stored question, answer, evidence and review reasons are customer content. | Clear the review copy when the source is denied, held or removed, or the parent session expires or is removed. Preserve review and usage metadata under tenant retention. Include the four certification tables in tenant removal and reconcile prior invalidations before serving restored content. Session transcripts and backups remain separate copies. |
| [Review queue](../guides/review-queue.md) | Tenant data and audit owners. Treat reasons and reviewer identities as customer content. | Retain `review_actions` and operation receipts with tenant history. Include them in tenant removal and restore with the original `gate_findings.finding_id` values and sequence. No automatic purge. Check current subject access before reading history or replaying a result. Interaction rows omit both bodies. |
| [Answer feedback and vocabulary proposals](../api/rest.md#answer-feedback-and-vocabulary-proposals) | Tenant audit owner and named author. Notes, reasons, proposed groups and citation identities are customer content. | Retain with tenant history. Include `curation_records` in tenant removal and restore procedures. No automatic purge or cascade. Missing turns and denied sources withhold feedback. Authors retain their own history after a clearance change while scope, runbook and retention allow it. Interaction rows omit both bodies. Key receipts contain no record text. |
| [Application credentials](../guides/application-credentials.md) | Tenant credential administrator and audit owner. Application and subject, service owner, purpose, policy revision, proof digest, receipts and refusal counts | Revocation and expiry retain attribution and proof consumption. Reconcile these records, including the active policy revision and digest, before serving a restore. Grant management and exchange omit credential bodies from interactions. |
| Sessions and interactions | Tenant audit owner and session uid; query, hit text, completion, provenance, hierarchy decisions, capped request/response JSON | Session close/expiry and runbook removal preserve history. A request-body cap is not an erasure guarantee; scope checks do not recall delivered content |
| Ledger and projections | Tenant lineage owner; claims, values, evidence, anchors, promises, digests, gate findings and governance metadata | History is intentionally append-only. Deleting a projection would not remove the events from which it can be rebuilt |
| Code Mode | Tenant evidence and database operators. Stored programs can contain sensitive text. Server offers no read route. | A purge deletes the program with its evidence. A legal hold keeps it until both purge and hold release have occurred. With the sweep off or no expiry, programs stay until explicit purge. Completion records contain digests and usage only and have no automatic expiry. Leases expire at the request deadline. |
| Code Mode queue (initially disabled) | Server and database operators. Queue rows contain tenant, token and invocation identifiers, digests, sizes, ownership and deadlines. They contain no program, table or result bytes. | Completion removes the run and its drain intent. Uncertain cleanup retains the run until confirmation or recovery after the execution deadline plus two seconds. Recovery needs a live Server. Routing, fairness, process identities and ticket counters persist across restarts. The tenant and time index on `mcp_compute_completions` adds no automatic expiry. |
| Sealed evidence | Sealing tenant and evidence operator; result bytes, manifest, grants and access audit | Byte purge retains the metadata row and reports `evidence-expired`; manifests/answers/audit copies remain. Access audit does not contain sealed rows |
| [Evaluations in the console](../guides/console-evaluations.md) | Tenant operators who start runs, and the database operator. Questions, expected answers, scores, source names and what decides about the rights of the starter. The answers stay in their sessions. | An operator deletes the keys or the run. By default the keys go when all answers are graded. Include `evaluation_runs` in tenant removal: its questions, keys and outcomes go with it. Backups keep earlier copies |
| Console action audit | Tenant console operators and management callers. Action identifiers, verified operator attributes, public target identifiers, outcomes and timing | PostgreSQL retains the records with no automatic expiry. The memory store retains them until restart. Console revocation does not erase audit history |
| Definitions, drafts and control records | Tenant configuration owner or deployment operator; full YAML, interview documents, policies, accounting/usage evidence, identities and diagnostics, and the [inference](../guides/inference-endpoints.md) probes, bindings and their history, attempt attribution, stage events and shadow measures (no query or passage content) | Draft/runbook removal is soft; configuration replacement, idempotency TTL and operational snapshot updates each have narrower purposes than source erasure |
| Exports, providers and logs | Recipient/provider/log-sink operator; downloaded originals/evidence, bundles, reports, prompts, completions and diagnostics | Server cannot recall delivered bytes. Destination retention, holds and deletion evidence require their own policy |
| Backups and replicas | Database/object-storage operator; SQL dumps/base backups/WAL, object versions and snapshots | A database restore excludes external source/evidence/artifact bytes. Replication is availability, not backup or erasure |

Runtime ledger and collection partitions inherit their parent policies and appear
as declared artifact families. The checker does not enumerate live database
partitions. In-memory stores lose their maps on process exit; host dumps/snapshots
and external copies remain separate. Full persistent sessions require PostgreSQL.

## Evidence purge and holds

The existing [evidence implementation](../../src/munarium-server/src/evidence_api.rs)
deletes bytes **before** marking a row purged. A failed byte deletion leaves the
row due for retry; a failed mark leaves a subsequent sweep to finish. Marking the
row first would lose that retry without durable pending-cleanup work. This
inventory preserves the ordering.

The due scan excludes held evidence and operator purge checks a hold before
deleting bytes. SQL state and object deletion are separate operations: a hold
placed concurrently with a scan/deletion is not guaranteed to win. Existing
claim-once and hold fixtures do not prove an atomic hold-versus-purge protocol.
Hold retention also does not expand a caller's authority to read evidence.

## Restore and any future erasure contract

Follow [backup and restore](backup-restore.md) and the separately authorized
[index deletion procedure](index-deletion-runbook.md). An older backup can restore
previous eligibility, revoked-token state, soft lifecycle state or a pre-purge
evidence row. Restoring external storage can also restore previously deleted
bytes. Keep restored instances isolated until required exclusion, revocation,
removal, purge and hold decisions have been reconciled.

The durable source-retention journal must be replayed before a restored instance
serves; its [contract](source-retention.md#restore-upgrade-and-rollback) describes
the export, holds-first replay and remaining backup limits. This does not prove
a general erasure guarantee. Any broader mode must commit
read/retrieval denial and durable pending cleanup before asynchronous erasure,
use stable identities and idempotent retries, protect shared ownership, define
holds and deadlines, and account for exports and backups. A pin that must become
unavailable must not recreate erased content by rebuilding from retained sources.
These requirements do not authorize changing the existing evidence purge order.

## Coverage and limits

| Fixture or check | Surface/mode established | Material limit |
|---|---|---|
| `retention_rebuild_excludes_old_text_but_preserves_pins_and_shared_sources` in [mirror integration](../../src/munarium-retrieval/tests/mirror_integration.rs) | Current rebuild excludes old source text; inactive PostgreSQL chunks can be retired; immutable historical citation text survives warm L0, a new executor using existing L1, and cold L1 hydration; another collection's old version remains and its rebuild reads the retained replacement source | Requires PostgreSQL. Reopen/hydration is not a process-crash or backup-restore test. This proves retention and exclusion, not physical erasure |
| `artifact_process_recovery` in [process recovery](../../src/munarium-retrieval/tests/process_recovery.rs) and [datastore round trips](../../src/munarium-datastore/tests/round_trip.rs) | Artifact recovery, immutable records and historical pins | Does not establish deletion of every retained copy |
| `a_purge_is_claimed_once` and `a_hold_can_be_placed_and_lifted_after_sealing` in [store integration](../../src/munarium-store-pg/tests/pg_integration.rs) | Conditional evidence state transition and hold placement/lifting, with store parity | PostgreSQL coverage needs a database. Claim-once marking does not make the byte-delete/mark sequence atomic |
| Purge, expiry, replay and hold fixtures in [evidence routes](../../src/munarium-server/src/evidence_routes.rs) | Existing evidence-byte removal, retained metadata, unavailable reads and evidence-only protected retention | No injected object-delete/mark failure or simultaneous hold race is claimed |
| [Vocabulary transport fixtures](../../src/munarium-server/src/v12_tests.rs) | Authorization, generation and revision changes used by cache invalidation | Does not erase provider prompts, historical backups or caller caches |
| [Inventory negative controls](../../tools/test_retention_inventory.py) | Added SQL table/column, JSON-array payload, declared artifact and datastore component kind fail without policy; missing modes/origins/coverage and malformed/duplicate JSON fail | Declaration completeness is not proof of runtime policy enforcement |

Unqualified scenarios include general source erasure through a pinned session,
all-node removal after restart, restore from pre-removal state, shared-source
physical deletion, atomic hold placement against deletion, partial cleanup failure
and recipient/provider/backup deletion. No passing registry check closes these
gaps. Future work must name the mode and surface tested instead of reporting a
single undifferentiated deletion pass.

## Keeping the registry current

Stage 1 platform custody includes the current authority projection, immutable
transition receipts and governing artifacts, and the reserved tenant/version
mapping for decision records. The inventory also declares the independently
retained authority checkpoint and decision/replay payloads stored in the reserved
ledger and claim projections. These payloads can retain evidence and policy inputs
after an original source is removed; source cleanup does not erase those copies.

Current mTLS and governing authority control admission; record reads additionally
require current Warden evidence. Authority restore fencing requires the checkpoint
to survive independently of a database rollback. It does not independently fence
the decision-ledger head. There is no platform erasure API, automatic expiry or
general legal-hold contract. See [Stage 1](../reference/platform-stage1.md) for the implemented
admission, checkpoint recovery and immutable-record guarantees.

Run from the repository root with Python 3.9 or later:

```powershell
python server/tools/check_retention_inventory.py
python -m unittest discover -s server/tools -p test_retention_inventory.py
```

The workspace integration test
[`retention_inventory.rs`](../../src/munarium-server/tests/retention_inventory.rs)
runs the same suite, including the actual inventory comparison, so the existing
offline `test.ps1` workspace tier and automatic workspace CI include the gate.
The bridge tries `python3`, `python`, then `py`; the test-only `RETENTION_PYTHON`
override accepts an explicit interpreter path. Missing Python fails the test.

For SQL changes, update every table/column entry and describe each JSON payload.
Unsupported table DDL fails for deliberate parser review. For a new artifact
family, add its producer/storage origins to the separate
[artifact declarations](../../retention/artifacts.json) and add its inventory
policy. `ComponentPurpose` variants are discovered independently from the Rust
model, so adding a datastore component cannot pass just by omitting a declaration.

This is a declared-surface checker, not a data-flow analyzer. It cannot infer new
keys inside existing JSON, an undeclared archive format, an unmarked cache, new
dynamic SQL, a provider's storage practices or a deployment's backup topology.
Reviewers must trace new writers and copies and update declarations. Negative
controls prove that known declarations cannot silently lose their policies; they
do not prove that arbitrary new content storage is automatically discoverable.

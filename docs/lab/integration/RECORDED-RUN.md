# Recorded integration pilot — 6 December 2026

This is a small local pilot on Windows with Docker Desktop, not a benchmark.
The corpus and questions were authored together and are not held out. The
grader measured evidence retrieval, not generated-answer accuracy. The separate
Server–Lens CPU/CUDA pilot below used a different 12-question authored corpus;
do not combine its scores or latencies with the Matrix landing run.

## Versions

| Component | Run identity |
|---|---|
| Docker Engine | 29.8.0 |
| Server | 1.5.2, source revision `1b841fd870de73ebcd1f24a62397183cf132235d`; local image ID `sha256:1a01b85cb1a3051063b031b8beeb6245c5cb30c783b8e1af9cba319a2c5415ce` |
| Matrix | 1.5.1, OCI digest `sha256:8387a0fb6be06a8beb62fb8a9817edb0fb32e7a10e0ee4d041f29d800dfcb1ba`; image revision `7f7c7be01bb4b066846d39307497793f499c0353` |
| Lens | 1.5.2 CPU, OCI digest `sha256:976e32d7831070398719bf503df9162db145e490284eea9eac7640ceca3971e3` |
| PostgreSQL | 16.16; `pgvector/pgvector:pg16`, OCI digest `sha256:484e838076e04939d27d3e176e91c86eea96236126023be8d3059761122e579f` |

The Matrix source review also inspected `origin/main` revision
`db9eb6a5603ae7e65d59f58721a1a18cb66ee143`.

The separate native folder-source run used Matrix 1.5.2 local image ID
`sha256:d1bde72bb58d6e303cfa747d6a784567d7d8ce4f7e64b2096783fcda901da91d`,
built from Matrix `feat/local-folder-source` revision
`f7d72258b9c6019f8f4baff45844d6ab8a1a2100`. This is a development image;
the original landing comparison below used Matrix 1.5.1.
The later combined-candidate run is recorded separately below. The earlier
landing comparison and folder-source run retain their original image identities.

In a fresh stack prepared for the folder-source run, Matrix 1.5.1 again
materialized 8 ticket rows, then processed the 3 insert, update and delete
events. Server's current deleted row contained a tombstone. The separate
restricted-collection governance checks passed, as did the 768-dimensional
Lens probe. The earlier comparison below remains the JSONL landing pilot.

## Steps and evidence

| Step | Outcome |
|---|---|
| Source and first sync | Pass: a read-only, RLS-subject PostgreSQL role and `pgoutput` slot; Matrix uploaded 8 ticket rows and 12 JSONL landing records. |
| Row changes | Pass: the next CDC sync processed and uploaded 3 records for an insert, update and delete. Server's current delete record contained the source-deletion tombstone. |
| Synced-folder changes | Pass for **landing records**: after one edit and one addition in a OneDrive-synced folder, the second sync read 13 records, uploaded 2 and skipped 11. This did not exercise native document sync or the Graph connector. |
| Point-in-time via retained index versions | Pass in the fresh stack: pinned old hash and semantic searches returned the pre-change chunk text and hash; their new active indexes returned the changed text and hash. `GET /v1/sources/{id}` reported current metadata, and a direct read of the PostgreSQL source store returned current bytes. Raw source bytes are current-only; old index chunks remain searchable only while their versions are retained. |
| Hash indexes | Pass: explicit approvals activated indexes containing 9 ticket chunks and 13 policy chunks. |
| Hash grade | 9/10 evidence cases passed. No completion was requested. |
| Lens probe and build | Pass: discovery, 768-dimensional embedding and reranking probes passed. Semantic builds covered 9/9 and 13/13 chunks. |
| Shadow | Partial: across two passes, 40 semantic comparisons completed; 18 reranks compared, 10 were overloaded and 12 timed out. Shadow was disabled after review. |
| Lens enrollment and grade | Pass for enrollment: both collections used the semantic indexes. Evidence grade 9/10; the same case missed. |
| Governance | Pass for the tested boundaries: another tenant got 404 for the source and collection; level 0 and level 1 without `support` got 403 for the restricted runbook; level 1 with `support` retrieved six hits. A per-user audit report recorded the grader's sessions and turns. |
| Citations and provenance | Pass for inspected retrieval responses: hits had source path, ID and content hash, and envelopes named source paths and chunk IDs. Paths identify Matrix-rendered records; this was not a native file connector. |
| Ledger point in time | Pass for a **separate** ledger example: an accepted sequence-1 fact, disputed sequence-2 claim and accepted sequence-3 correction left the original fact visible at `as_of_seq=1`. This does not prove point-in-time reads of Matrix source updates. |
| Rollback | Pass: both collections returned to their prior hash index IDs; a fresh hash grade reproduced the baseline ranks. |

The first PostgreSQL sync was refused because its publication lacked the
explicit row filter required for an RLS-protected table. Adding a filter
equivalent to the fixture's policy made the retry succeed. An initial landing
resync using a different manifest path was refused as `schema_drift`; a fresh
test tenant using one stable manifest path completed both snapshots.

## Evidence grades and latency

Ranks are the first expected source in the top six; `—` means it was absent.
Hash and Lens each passed 9/10. They did not produce answers, so the scores are
not answer-correctness grades.

| Case | Hash rank | Lens rank |
|---|---:|---:|
| q01 | 1 | 1 |
| q02 | 1 | 1 |
| q03 | 2 | 1 |
| q04 | — | — |
| q05 | 1 | 1 |
| q06 | 2 | 1 |
| q07 | 2 | 1 |
| q08 | 1 | 1 |
| q09 | 1 | 1 |
| q10 | 1 | 1 |

Session-plus-turn nearest-rank latency over ten cases was p50 116.2 ms and
p95 341.6 ms for the initial hash pass, and p50 2,799.9 ms and p95 4,459.9 ms
for Lens. The Lens pass spaced cases by one second outside the timed request.
The machine was running another test concurrently; the passes were not a
controlled load comparison. Semantic build elapsed time from job submission to
completion was 2.805 seconds for tickets and 3.664 seconds for policies,
including queue time; claimed-to-completion time was 0.531 and 0.931 seconds.

## Findings

- **Matrix capability gap:** the stock image's object-store document sources
  reject custom endpoint settings and construct public AWS or Azure HTTPS
  endpoints. The emulator tests inject builders directly. MinIO and Azurite
  therefore could not be configured as stock document sources for this pilot.
  See [object-store configuration](https://github.com/iokaio/munarium-matrix/blob/7f7c7be01bb4b066846d39307497793f499c0353/src/munarium-matrix-docsource-objstore/src/lib.rs#L90)
  and the [emulator tests](https://github.com/iokaio/munarium-matrix/blob/7f7c7be01bb4b066846d39307497793f499c0353/src/munarium-matrix-docsource-objstore/src/tests/emulator.rs#L193).
- **Matrix documentation:** the [local verification section](https://github.com/iokaio/munarium-matrix/blob/7f7c7be01bb4b066846d39307497793f499c0353/docs/adapters/document-object-stores.md#L193)
  should say explicitly that emulator tests inject internal builders and do not
  establish configurable emulator endpoints in the released service.
- **Matrix landing documentation:** the manifest path participates in the
  observed schema fingerprint. The landing guide should explain that changing
  the path between revisions can trigger drift, and show a stable manifest path
  with separately versioned data files.
- **Source history boundary:** the PostgreSQL source store updates bytes at the
  same path. Use retained index versions for historical chunk text and hashes;
  do not treat current source bytes as a historical original. See
  [the store implementation](../../../server/src/munarium-store-pg/src/sources.rs).
- **Lens shadow:** the overload and timeout receipts above are observed failures;
  their cause was not isolated in this shared-machine run.

## Retained-index point-in-time checks

The historical ticket check below began with an amended invoice, whereas the
current seed starts with a duplicate invoice and the procedure changes it to amended.
The earlier landing grade used a 30-to-45-day edit; the current fixture and
answer key use a 45-to-60-day edit. These changes do not alter the recorded run.

These checks ran in the fresh Matrix 1.5.1 stack using the fictional ticket
201. The collection had `retireOld.keep_versions: 2`; retention bounds how
long inactive chunks remain searchable. Server's source metadata endpoint
returns metadata, so current raw bytes were read directly from the disposable
PostgreSQL source store. This is separate from the ledger `as_of_seq` example.

| Index path | Pinned pre-change result | Active post-change result |
|---|---|---|
| Hash | `idx-0b95f0a24a935fe7`: “Sent an amended invoice.”; source hash `56fae0d78390f4ac76962dccd520fad63549a13289a02ef005bd8f2f9db5bef1` | `idx-1f72879d41aea3bd`: “Sent an updated invoice with the corrected tax total.”; source hash `e640c26dd90c0dbc8b7332ffa78efd1ab2ccc19a2521e453d5d25952eb697977` |
| Lens semantic | `idx-cf003c2a91da492d`: “Sent an updated invoice with the corrected tax total.”; source hash `e640c26dd90c0dbc8b7332ffa78efd1ab2ccc19a2521e453d5d25952eb697977` | `idx-9dc3d0d70e2767ef`: “Sent an invoice corrected for the new shipping fee.”; source hash `b02737d1b31f0927dfecf965a88ad5fbbde165672b20548a18a0324cdd2ee9d2` |

For each pair, the old index was built and activated before the Matrix source
change; the changed row was resynced and a new index built and activated. Both
pinned and active `/v1/search` responses returned HTTP 200, the expected text
and the hash shown. The final source metadata hash matched the active semantic
result, and the source-store bytes contained the shipping-fee text. The semantic
cutover rolled back to the prior hash index before enrolling the new semantic
index. The separate folder-source history check is recorded below.

## Native local-folder source

Matrix 1.5.2 read a OneDrive-synced folder through a read-only bind mount.
The initial completed scan uploaded 13 fictional Markdown files and Matrix's
management status recorded source-item identity, path and SHA-256 version.
The first Server hash index contained 13 chunks. This used the native local
filesystem connector, not Microsoft Graph; the folder connector does not map
per-file ACLs.

One document changed from 45 to 60 calendar days and a fictional warranty
document was added. Matrix recorded a new SHA-256 version for the edited file;
Server's two bulk receipts had different content hashes at the same source ID.
This is a replacement at that source path, not a demonstrated ledger
supersession chain. A different file was moved out of the source folder to
exercise absence: the requested filesystem deletion was blocked by automatic
command review, so this run does not claim that it deleted the host file.

A completed automatic scan queued a `deleted` denial for the absent item.
For a negative control, a selected fictional `.partial` marker was present while
a second file was temporarily absent. The incomplete scan recorded the marker
as `temporary`, kept the second item present and produced no denial for it.
The second file was restored and the marker moved out before the next complete
scan. The first absent file's Server source still returned 200 until the
operator applied its pending denial; it then returned 410, and the Matrix denial
was acknowledged. This denial is permanent for that disposable Server path.

After the change, the new hash index returned the edited and added files at
rank 1 for their respective test queries. A semantic build covered 14/14
chunks, two shadow searches each recorded semantic and reranking comparisons,
and Lens enrollment returned both files at rank 1 with embedding and reranking
stages applied. The 14-chunk build occurred before the operator applied the
pending denial, so it included the still-authorized removed source; this is
not a post-denial rebuild measurement. Rollback restored the preceding hash
index before the denial was applied.

For the edited document, a search pinned to old hash index
`idx-3c970d1765054f47` returned the 45-day text and source hash
`9a44d1cb9c545806995489ba2d35da4c9a88d07ed1c83d61a0122963c1a658d0`.
The active new hash index `idx-38e25e72b47252ab` returned the 60-day text and
hash `1d4955e25a4aa39324ab3f2b351fee0e75c93de58d9dddf62f4b3eaaff9b3bd4`.
Current source metadata had the new hash. The old text and hash remain
available only while that index version's chunks are retained; source bytes
at the logical path are current-only.

## Separate Server–Lens CPU pilot

The separate pilot used the same Server image and source revision listed above,
and the same CPU Lens image digest. Its 12 authored questions and corpus were
distinct from the Matrix landing pilot. It graded the rank of the expected
passage, not generated-answer correctness; the questions were not held out.

| Retrieval path | Expected passage in top 6 | Ranked first | Session-plus-turn p50 | p95 |
|---|---:|---:|---:|---:|
| Hash only | 6/12 | 3/12 | 22 ms | 46 ms |
| Lens CPU | 12/12 | 12/12 | 254 ms | 308 ms |

The measurements are a small local pilot, not a capacity or latency benchmark.
The CPU run completed its Server probe, semantic build, shadow comparison and
enrollment. A wrong Lens bearer produced 401; stopping Lens during a required
inference stage produced 503. Binding a 4,097-dimensional embedding was refused
with 400. Applying its provider configuration was a separate operation and
returned 200. The pilot also exercised governance boundaries and rollback.

## Separate Server–Lens CUDA pilot

The CUDA run used Lens 1.5.2 CUDA image digest
`sha256:59c786708802c6f54cbc2c8eb0c430d607d9b7a84edaf4b510a36c6e2befd928`
on an NVIDIA GTX 1650 Ti. On the same 12 authored questions, the expected
passage was first for 12/12, with session-plus-turn p50 550 ms and p95 897 ms.
These local measurements do not establish that CUDA is slower for other loads
or hardware.

The second tenant received 404, compartment checks passed, and rollback to
hash retrieval reproduced all 12 baseline ordered hit lists. For operator
commands, provider application uses `rw`; enrollment and other mutations
include `X-Munarium-Uid`. The corresponding Server documentation defects are
being addressed separately in [PR #95](https://github.com/iokaio/munarium/pull/95).

## Combined Matrix 1.5.2 candidate on published Server

This follow-up used Server `docker.io/iokaio/munarium:1.5.2` at OCI digest
`sha256:c5317d55023832ef09816f7aa5fd5ed3ddbac007fc3f268be86cf7fbdcb37f89`
(local image ID `sha256:68bd9ccc65c72dc20d3ecde938dce87b838e2ee56e9ff12bda7c12cc1bafdc54`,
revision label `1d21c9a9f8583de82ada355447960363a393ae53`), the CPU Lens
image listed above, and Matrix local image ID
`sha256:d21184bdf86f913568bdade37884a1d1466e0320d33623baa8ae2342cb1e9d3d`.
The maintainer identified the Matrix source as `integration/matrix-1.5.2` at
`9477d9f0b817d54406c9ba885f3264aebcfc23ea`; the image revision label says
`unknown`, so it does not independently establish that source identity.

| Check | Observed result |
|---|---|
| PostgreSQL CDC | Pass: eight initial rows; a later sync processed three changes for an insert, update and delete. The deleted row's current materialization contained a deletion tombstone. |
| Joined PostgreSQL query documents | Pass: September and October paths were published, each with two sections and separate evidence IDs. Their four evidence records resolved to one and two rows per section respectively. Both paths appeared in hash and Lens searches. A changed republish of the September slice was refused with `query_document_slice_changed`; a past slice without declared history was refused with `query_document_history_required`. |
| DynamoDB Local query documents | Pass: the actual Matrix service reached the pinned local service image using a shared network namespace. Two separately named paths captured amounts 100 and 200, then 100 and 250; each evidence record resolved to its corresponding rows. Both paths appeared in hash and Lens searches. Backfill without declared history was refused with `query_document_history_required`. |
| Cosmos Linux emulator | Pass: the pinned emulator started and the actual Matrix service published two paths before and after adding an item. Hash and Lens searches returned both, and their evidence resolved to two and three rows. The semantic build covered all six chunks; rollback restored the hash index. |
| Class logins | Pass: class `a` returned row 1 and class `b` returned row 2 using their respective PostgreSQL logins. A multi-class Mode A sync to a shared destination was refused with `sync_destination_not_isolated`. |
| Governance | Pass: level and compartment checks, another tenant's 404 responses, provenance retrieval and a per-user turn audit passed. |
| Rollback | Pass for both query-document collections: the active index IDs returned to the preceding hash indexes. |
| Native folder changes | Pass for synchronization and deletion detection: a read-only initial scan indexed 13 files; an edit and addition were synchronized. Hash and Lens searches each ranked the changed and added documents first before deletion. The operator deleted a file on the host; a completed scan queued its `deleted` denial, which was applied and acknowledged. Post-denial search and rebuild failed as described below. |
| Version and pin | Pass for the tested wire bundle: the candidate source export and Server source at the image revision both specify contract 0.1.0 and bundle digest `2f35a515db4501a0320f51335e3d212796f757f06af6f309f8b3f639305ced96`. Matrix sealed and published through Server 1.5.2. Its startup check initially reported `unknown`; after restarting Matrix with Server ready, `/version` reported both versions 1.5.2 and compatibility `exact`. Server pins publisher revision `67074b7692ed0e80553aba2c735a378932966a95`; the candidate image label does not independently establish its source revision. |

For the two PostgreSQL paths, the first expected document ranked first and the
second ranked second in both hash and Lens searches for `fictional event
amounts`. For DynamoDB, the before/after paths ranked 2/1 with hash and 1/2
with Lens for `customer balance`. These are four document retrieval checks,
not a new question-set grade or a latency benchmark. The earlier grade and
latency tables above retain their original scope.

The folder edit changed the same source path from 60 to 75 calendar days.
Pinned hash index `idx-c7a778c566f11288` returned the earlier text and hash
`1d4955e25a4aa39324ab3f2b351fee0e75c93de58d9dddf62f4b3eaaff9b3bd4`;
the active hash index `idx-0075aac5ba9992bc` returned the new text and hash
`5e776ca47a04f4b699fc104e0da8366d9f2ca4a0c02be08d47f63f0869aa921a`.
Current source-store bytes contained the new text. The new semantic index had
14/14 vectors, shadow comparisons completed, and enrollment and rollback
succeeded. The history result lasts only while the old index chunks are retained;
raw bytes for a source path remain current-only. The ledger `as_of_seq` check
above is separate.

After the operator deleted the fictional warranty file from the host folder, a
completed Matrix scan queued its `deleted` denial. Server returned HTTP 200 for
the source before the operator applied that denial and 410 afterward; Matrix
acknowledged the event. This was a real host deletion.

A separate fresh stack repeated the incomplete-scan control with the combined
candidate. After a completed baseline, a second fictional document was moved
temporarily out of the folder and a selected `.partial` file was added. Matrix
recorded the marker as `temporary` and queued no deletion. Once the marker was
moved out, the next completed scan queued `deleted` for the absent control
document. The control document was restored. This checks scan completeness;
the preceding warranty-file test is the real host deletion.

**Server product finding — post-denial collection usability:** after the denial,
searches for `returns`, `exchange window` and `warranty` in the existing folder
collection all returned HTTP 410 `source-denied`. Starting the same prefix-bound
runbook to rebuild the index returned HTTP 500; the Server log identified
`source is denied by retention policy`. To reproduce, ingest two files under a
prefix, build and activate a collection over that prefix, deny one source with
`POST /v1/source-retention`, then search the collection and rerun the runbook.
The post-denial collection cannot be considered successfully rebuilt or searched
in this pilot. The prior hash and Lens ranks were recorded before the denial.

## Rebuilt Matrix candidate follow-up

The published Matrix 1.5.2 image supersedes the local candidate used below.

A separate rerun used the published Server 1.5.2 OCI digest
`sha256:c5317d55023832ef09816f7aa5fd5ed3ddbac007fc3f268be86cf7fbdcb37f89`,
Lens 1.5.2 CPU digest listed above, and local Matrix image ID
`sha256:34cf806c3eda45d2802577604d81e436f75690a49f2113b080d9808b61566081`.
The maintainer identified its source as Matrix `integration/matrix-1.5.2`
revision `dc1ce49a286a8eac2496860ef72769233ccbb13a`; the image revision label
is `unknown` and does not independently establish that source revision.

| Check | Result |
|---|---|
| PostgreSQL query documents | Pass: two dated documents, each with joined and events sections, were indexed and returned by hash and Lens search. Four distinct evidence records resolved to one row in each first-slice section and two rows in each second-slice section. |
| History and republish refusals | Pass: a literal past Date without history and a past slice whose statement did not compare the declared effective-time field to its slice parameter both returned 400 `query_document_history_required`. A changed republish returned `query_document_slice_changed`; the original remained published. |
| DynamoDB Local | Pass: with `MUNARIUM_MATRIX_DYNAMODB_LOCAL=1` on the Matrix service, two captures reached the pinned DynamoDB Local service through the shared loopback network namespace. Hash and Lens searches found both documents; their evidence resolved to amounts 100 and 200 before, and 100 and 250 after the change. |
| Folder sync | Pass: the read-only OneDrive-synced folder produced 13 Matrix items and 13 Server sources. This brief rerun did not repeat the deletion control above. |
| Class logins | Pass: class `a` returned row 1 and class `b` returned row 2 through their respective PostgreSQL logins. Multi-class Mode A to a shared destination was refused with `sync_destination_not_isolated`. |
| Lens and rollback | Pass: the 768-dimensional probe passed; semantic builds covered 12/12 PostgreSQL chunks and 8/8 DynamoDB chunks. Shadow recorded two semantic and two rerank comparisons. Both searches disclosed applied embedding and reranking; rollback restored the preceding hash indexes. |

This rerun did not retest the Server post-denial search and rebuild finding
above. It is a small local pilot, not a benchmark or a substitute for the
future review-fix checks requested by the maintainer.

## Published-image run

On 7 December 2026 UTC, a disposable Windows/Docker Desktop run used Server
1.5.2 index `sha256:c5317d55023832ef09816f7aa5fd5ed3ddbac007fc3f268be86cf7fbdcb37f89`,
Matrix 1.5.2 index `sha256:ca2ef662b4070eb619fe64497c90eda0d90baf23c86339f252eabc071b0cc4b0`
and Lens 1.5.2 CPU index `sha256:976e32d7831070398719bf503df9162db145e490284eea9eac7640ceca3971e3`.
The folder was a temporary local folder, not OneDrive. This is a small authored
pilot, not a benchmark or an answer-correctness test.

Initial sync uploaded 8 PostgreSQL rows and 12 JSONL records. After the edit,
Matrix processed 3 CDC changes and uploaded 2 of 13 landing records. Folder
sync, both retained-index history checks, the separate ledger `as_of_seq`
example, governance checks and rollback passed. The hash and Lens evidence
grades were each 9/10; q04 missed the expected outage document in both. Rollback
reproduced the hash ranks. Hash p50/p95 were 196.7/625.9 ms; Lens CPU p50/p95
were 4,877.7/9,686.8 ms, measured as session plus turn on this shared machine.
The Lens probe and 9/9 and 13/13 vector builds passed. Shadow recorded 20
semantic comparisons, 10 rerank comparisons and 10 overloaded rerank failures.

The folder negative control recorded the selected partial file as temporary,
with no denial until the next completed scan. A real file deletion produced
a Matrix denial, which was acknowledged after Server returned 410. As in the
earlier finding, folder search after denial returned 410 and a prefix-bound
rebuild returned 500, so post-denial retrieval did not pass.

The first landing-source introspection returned 403 and its sync failed because
the old fixture specified a class-specific credential. Changing the fixture to
`source_native` made introspection and sync pass. The retry used a new asset
version in the disposable stack; the checked-in fixture starts at version 1.

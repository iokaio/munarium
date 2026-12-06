# Recorded integration pilot — 6 December 2026

This is a small local pilot on Windows with Docker Desktop, not a benchmark.
The corpus and questions were authored together and are not held out. The
grader measured evidence retrieval, not generated-answer accuracy. A separate
CPU/CUDA report was not available for this record.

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

## Steps and evidence

| Step | Outcome |
|---|---|
| Source and first sync | Pass: a read-only, RLS-subject PostgreSQL role and `pgoutput` slot; Matrix uploaded 8 ticket rows and 12 JSONL landing records. |
| Row changes | Pass: the next CDC sync processed and uploaded 3 records for an insert, update and delete. Server's current delete record contained the source-deletion tombstone. |
| Synced-folder changes | Pass for **landing records**: after one edit and one addition in a OneDrive-synced folder, the second sync read 13 records, uploaded 2 and skipped 11. This did not exercise native document sync or the Graph connector. |
| Source history | Not established: changed uploads had the same source IDs and different hashes. The current PostgreSQL source-store bytes changed; no as-of read of the old source file was demonstrated. |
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
- **Server source-history gap:** the PostgreSQL source store writes bytes at a
  path with an update on conflict. This pilot could not perform the requested
  pre-change as-of source read, and the ledger sequence example is not a
  substitute. See [the store implementation](../../../server/src/munarium-store-pg/src/sources.rs).
- **Lens shadow:** the overload and timeout receipts above are observed failures;
  their cause was not isolated in this shared-machine run.

<!-- SPDX-License-Identifier: Apache-2.0 -->
# Roadmap: Server limits

**Raise Munarium Server's main default limits by roughly 2 to 20 times, and let
operators go much higher.** Many of today's limits are small and fixed in the
code. A customer who needs a larger answer, workbook or upload has to wait for
a release.

This page is a proposal. The "1.6 today" values were read from the source at
`c6c886f`, which has the same Server code as `476786b`. The proposed values
are starting points for testing. For implemented sizes and upgrade order,
see the [Server limits guide](../../server/docs/api/rest.md#server-limits).
In particular, the proposed evidence page sizes below predate the 10,000-row
ceiling on both REST and MCP. Server 1.7 raises the maximums for pages, lists,
reports and sealed evidence, and by decision keeps the defaults that callers
get today: 100 rows in an evidence page, 256 KiB in an MCP reply and an upload
grant of 15 minutes. The larger defaults below for these are not part of 1.7.

This page covers how much one request, document, answer or session may hold.
[Scaling](scaling.md) covers how many of them a deployment can serve at once.
[Quotas](operations.md#rate-limits-and-quotas-per-tenant-and-application)
stop one tenant from using it all. Raising limits safely needs all three.

## The limits that matter most

| What a customer runs into | 1.6 today | Proposed default | Proposed ceiling |
|---|---:|---:|---:|
| Citations in one checked answer | 4 | 50 | 500 |
| Retrieved text given to the model in a session turn | 16,000 characters by default, 400,000 at most | 64,000 | 4,000,000 |
| Collections in one `/v1.2/query` | 32 | 64 | 1,000 |
| Rows in one MCP evidence page | 200 | 1,000 | 10,000 |
| Evidence sealed in one call | 1 MiB | 8 MiB | 32 MiB |
| Cells in one spreadsheet's used area | 1,000,000 | 10,000,000 | 50,000,000 |
| Pages read by the local OCR library | 50 | 1,000 | 10,000 |
| Documents in one bulk upload session | 100,000 | 1,000,000 | 10,000,000 |
| Size of one uploaded document | 256 MiB | 1 GiB | 5 GiB |

The default applies to new installations. The ceiling is the highest value an
operator can set. The full lists are [below](#proposed-limits).

## Why raising the numbers is not enough

Four things in the current design decide which limits can simply change and
which need work first.

1. **Uploads are held whole in memory.** The
   [request middleware](../../server/src/munarium-server/src/middleware.rs)
   reads each body into memory before the handler runs, and the
   [source store interface](../../server/src/munarium-core/src/sources.rs)
   takes and returns complete byte arrays. Larger files need authentication
   first and streaming after it.
2. **Concurrency is counted in requests, not bytes.**
   [Admission](../../server/docs/ops/admission.md) allows 512 requests per
   plane, whatever their size. With larger requests, Server also needs a
   memory budget.
3. **Some limits are part of a document's identity.** Server includes the
   [isolated PDF limits](../../server/src/munarium-extract/src/isolated/mod.rs)
   in the extraction identity. Changing those limits makes the next build
   read the documents again. The library's OCR extractor includes its
   [page limit](../../server/src/munarium-extract/src/ocr.rs) in its own reuse
   identity. Server does not run that extractor or record its page limit
   with indexed text.
4. **Some limits control spending.** More context, more output tokens and
   more reranked candidates cost more on every paid call. They must not rise
   silently during an upgrade.

## Design

### One definition per limit

Today a limit can be a constant, an environment variable, a runbook range or a
database constraint. Move them into one typed table in the settings section
from [architecture Server item 5](architecture.md#5-settings-are-strings-read-anywhere).
Each entry has:

- a stable name, unit and description;
- the default and the ceiling;
- its kind: **acceptance**, **spending**, **answer quality**, **identity** or
  **protection**;
- whether a tenant, collection or runbook may set its own value.

The effective value is the narrowest one that applies: the request, runbook or
collection policy, then the tenant, then the deployment, then the ceiling.

### Limits people can see

- `GET /v1/limits` returns the effective values for the caller, so a client
  can size its requests instead of discovering a limit by failing.
- The console shows each limit, its current value, where it was set and how
  often it was reached.
- A refusal names the limit, its value and who can change it. Today some
  refusals say only "invalid answer status or size".
- A counter records refusals by limit name, without tenant or content labels,
  following the [telemetry profile](telemetry.md#principles).

### Protection that grows with the limits

- **Authenticate, then read.** Check the credential and the declared size
  before accepting a large body.
- **Stream large objects.** Add streaming reads and writes to the source
  store, with the hash computed as bytes pass through. Nothing becomes
  readable or citable until the full length and hash are verified.
- **Budget memory.** Each large operation reserves its bytes from a
  per-process budget and is refused with `overloaded` when none remain. The
  budget defaults to a share of the container's memory limit.
- **Move long work out of the request.** Above a set size, builds, extraction
  and evidence checks run as durable jobs that report progress.
- **Apply quotas.** Tenant quotas arrive before the higher ceilings are
  offered to shared deployments.

### Upgrades keep today's behavior

An upgraded deployment keeps its 1.6 values for spending and identity limits,
for settings that can change an answer, such as retrieval candidates, and for
shared resources, such as database connections. The console offers the new defaults as a reviewed change that shows the
expected effect, such as "18 collections will be re-extracted at their next
build". Limits that only decide whether a request is accepted can take the new
defaults at upgrade. New installations start with
the new defaults.

Older replicas do not understand the larger values. Do not raise a limit whose
value is stored until every replica runs the new version. A larger value inside
one request needs only the
[upgrade order](../../server/docs/api/rest.md#upgrading-request-limits).

## Proposed limits

"Fixed" means the value is compiled in. "Setting" means an operator can
already change it. Where a range is shown, 1.6 enforces both ends.

The last column says what must happen before a limit rises. Two words there
mark limits that need a decision as well as code:

- **Spending:** a higher value makes paid model calls cost more.
- **Identity:** a new value makes Server read affected documents again at the
  next build.

### Uploads and documents

| Limit | 1.6 today | Proposed default | Proposed ceiling | Needed first |
|---|---|---|---|---|
| One uploaded document, or one upload request | 256 MiB, fixed | 1 GiB | 5 GiB | Done in 1.7.3 for one document sent to `PUT /v1/sources` or `PutSource` (`MUNARIUM_DOCUMENT_BYTES`). The PostgreSQL store keeps 256 MiB. Requests to the JSON routes also keep it, because they hold the whole request in memory |
| Files in one batch or bulk chunk | 500, fixed | 5,000 | 10,000 | Done in 1.7.3 with 5,000, fixed |
| Documents in one bulk session | 100,000, fixed | 1,000,000 | 10,000,000 | Send the manifest in parts |
| Other JSON request bodies | 2 MiB, fixed | 8 MiB | 64 MiB | SL2 |
| Isolated PDF extraction: memory per document | 512 MiB, setting | 2 GiB | Operator's choice | Identity |
| Isolated PDF extraction: CPU and total time | 30 s and 60 s, settings | 300 s and 600 s | Operator's choice | Identity |
| Isolated PDF extraction: text produced | 64 MiB, setting | 256 MiB | 1 GiB | Identity |
| Isolated PDF extraction: documents at once | 2, range 1–64 | One per CPU core, up to 16 | 256 | Memory budget |
| Pages read by the local OCR library | 50, fixed | 1,000 | 10,000 | Identity. Run as a job |
| Spreadsheet used area | 1,000,000 cells, fixed | 10,000,000 | 50,000,000 | A reader that does not load the whole grid |
| Spreadsheet file: legacy XLS, or unpacked archive | 32 MiB, or 128 MiB, fixed | 128 MiB, or 1 GiB | 512 MiB, or 4 GiB | Same reader |
| Word document body, unpacked | 128 MiB, fixed | 512 MiB | 2 GiB | Streaming XML |
| Extracted text kept for reuse, per document | 16 MiB of text and 1 MiB of coordinates, fixed | 128 MiB and 16 MiB | 512 MiB and 64 MiB | A migration, because the [database also enforces it](../../server/src/munarium-store-pg/migrations/0090_extraction_cache.sql) |
| Paid document intelligence, per document | 100 MiB, setting | No change | The provider's own limit | None |

Sources: [`rest.rs`](../../server/src/munarium-server/src/rest.rs),
[`ingest_api.rs`](../../server/src/munarium-server/src/ingest_api.rs),
[`workbook.rs`](../../server/src/munarium-extract/src/workbook.rs),
[`docx.rs`](../../server/src/munarium-extract/src/docx.rs),
[`ocr.rs`](../../server/src/munarium-extract/src/ocr.rs) and
[document intelligence](../../server/docs/guides/document-intelligence.md).

Compressed formats need more than a size limit. Keep a limit on how far a file
may expand compared with its stored size, so a small hostile file cannot use
the larger allowance.

### Index builds

The [1.7 builder settings](../../server/docs/guides/datastore.md#postgresql-direct-build-preparation)
follow the memory, the processors and the free disk of the machine. The
proposed values below are what a large machine gets.

| Limit | 1.6 today | Proposed default | Proposed ceiling | Needed first |
|---|---|---|---|---|
| Direct build: memory for preparing sources | 256 MiB, up to 1 GiB | 1 GiB | 16 GiB | Memory budget |
| Direct build: sources prepared at once | 2, range 1–32 | 8 | 128 | Memory budget |
| Direct build: temporary disk | 8 GiB, setting | 64 GiB | Operator's choice | A check for free space at start |
| Vocabulary groups per collection | 200, fixed | 5,000 | 50,000 | Indexed vocabulary storage and matching |
| Phrases per vocabulary group | 2–12, fixed | 2–50 | 200 | Same |
| Vocabulary generation sample | 100 documents and 200,000 characters, fixed | No change | 1,000 documents and 4,000,000 characters | Spending |
| Cached embeddings per process | 10,000 entries, then emptied | 512 MiB, oldest removed first | Operator's choice | [SC4](scaling.md#proposed-scaling-work) |

The current [collection vocabulary guide](../../server/docs/guides/collection-vocabularies.md)
describes the indexed storage, partial updates and replica check. The write
limits after that check are 5,000 groups and 50 phrases per group.
`vocabulary.bytes` limits all phrase text in a collection to 16 MiB in UTF-8.
The larger proposed ceilings remain closed. A question adds at most 2,400 phrases.

Sources: [Datastore guide](../../server/docs/guides/datastore.md),
[`vocabulary_api.rs`](../../server/src/munarium-server/src/vocabulary_api.rs)
and [`providers_api.rs`](../../server/src/munarium-server/src/providers_api.rs).

### Questions, retrieval and answers

| Limit | 1.6 today | Proposed default | Proposed ceiling | Needed first |
|---|---|---|---|---|
| Question or search text | 8,000 bytes, fixed | 32,000 | 256,000 | Embed a shortened query when the model needs it |
| Session turn: retrieved text for the model | 16,000 characters, runbook range 4,000–400,000 | 64,000 | 4,000,000 | Spending. Cap at the model's context window |
| Session turn: final passages (`topK`) | 10, range 1–100 | No change | 1,000 | None |
| Session turn: candidates per collection (`candidateN`) | 50, range 1–1,000 | 200 | 10,000 | Exact or Datastore search above 1,000. pgvector's search setting stops there |
| Session turn: collections searched at once | 4, range 1–16 | 8 | 64 | Larger database pool |
| Session turn: collections selected | Up to 64 | No change | 1,000 | Bounded fan-out |
| `/v1.2/query`: collections | 32, fixed | 64 | 1,000 | Same |
| `/v1.2/query`: passages | 24, range 1–32 | 50 | 500 | Spending |
| `/v1.2/query`: text for the model | 60,000 characters, range 2,000–100,000 | 200,000 | 4,000,000 | Spending |
| `/v1.2/query`: candidates per index | 12, range 1–100 | 50 | 1,000 | None |
| `/v1.2/answers`: supplied sources | 32 sources and 100,000 bytes, fixed | 200 and 2 MiB | 1,000 and 16 MiB | Spending |
| Checked answer: citations | 4, fixed | 50 | 500 | Change the prompt, response check and evaluation cases together |
| Checked answer: length | 16,000 bytes, fixed | 64,000 | 512,000 | Same |
| Session answer: output tokens | 2,048, range 256–16,384 | 8,192 | 128,000 | Spending |
| Other model calls: output tokens | Up to 65,536, or 100,000 in collection policy | No change | 128,000 | Spending |
| Reranked candidates | 20, range 2–100 | 50 | 1,000 | [Lens limits](scaling.md#proposed-scaling-work) raised to match |
| Inference calls at once, per process | 8, range 1–1,024 | 32 | No change | Lens capacity |

Sources: [runbook validation](../../server/src/munarium-runbooks/src/validate.rs),
[`answers_api.rs`](../../server/src/munarium-server/src/answers_api.rs),
[`query_api.rs`](../../server/src/munarium-server/src/query_api.rs),
[`governance_api.rs`](../../server/src/munarium-server/src/governance_api.rs),
[token budgets](../../server/docs/tokenbudgets.md) and
[`inference.rs`](../../server/src/munarium-server/src/inference.rs).

**More is not always better.** Extra passages can lower answer quality as well
as raise cost. Change a retrieval or context default only after a
[frozen evaluation](../../server/docs/guides/frozen-evaluation.md) shows it
helps. The ceilings can rise without that evidence.

Semantic search reads every vector in the index version, whatever these limits
say. Large semantic collections also need the approximate index in
[core C14](core.md#work-units).

### Evidence, MCP and reports

| Limit | 1.6 today | Proposed default | Proposed ceiling | Needed first |
|---|---|---|---|---|
| Evidence sealed in one call | 1 MiB, fixed | 8 MiB | 32 MiB | SL2. Agree with Matrix, whose queries also stop at 1 MiB by default |
| One sealed artifact | 256 MiB, fixed | 1 GiB | 5 GiB | SL3 |
| Time to use an upload grant | 15 minutes, fixed | 1 hour | 24 hours | Grants stay single-use |
| Rows in one REST page | 100, up to 1,000 | 1,000 | 10,000 | [UX11](application-apis.md#u7-evidence-row-reads) |
| Rows in one MCP page | 100, up to 200 | 1,000 | 10,000 | UX11 and the MCP reply size |
| MCP reply | 256 KiB, setting | 2 MiB | 16 MiB | Client qualification |
| MCP request | 1 MiB, setting | 4 MiB | 32 MiB | SL2 |
| MCP `ask`: collections | 16, fixed | 64 | 1,000 | Same as `/v1.2/query` |
| MCP `list` page, and `get_session` turns | 100, and 10, fixed | 500, and 50 | 1,000, and 200 | MCP reply size |
| Report rows per request | 1,000, or 200 for some lists, fixed | 1,000 | 10,000 | Cursor paging on every report |
| Computed evidence | Not available | See [Code Mode limits](codemode.md#limits) | See Code Mode | Code Mode's release checks. The large profile needs SL3 |

Sources: [`evidence.rs`](../../server/src/munarium-core/src/evidence.rs),
[`mcp_tools.rs`](../../server/src/munarium-server/src/mcp_tools.rs),
[MCP settings](../../server/docs/ops/mcp.md) and
[`reports_api.rs`](../../server/src/munarium-server/src/reports_api.rs).

An MCP reply carries its result twice, as text and as structured content. At
256 KiB, a 1,000-row page has room for about 130 bytes per row in each copy.
Raising the row limit without the reply limit would only change which error
the agent sees.

Matrix has its own limits. A query seals at most
[500 rows and 1 MiB by default](../../matrix/src/munarium-matrix-types/src/assets.rs),
and a source at most 10,000 rows and 8 MiB. Both are settings, and the
smallest one wins. Larger evidence limits in Server help Matrix evidence only
when these rise as well. SL6 includes reviewing the defaults with Matrix.

### Requests and shared resources

| Limit | 1.6 today | Proposed default | Proposed ceiling | Needed first |
|---|---|---|---|---|
| Requests in flight per plane, per process | 512, setting | No change | Operator's choice | Add the memory budget beside it |
| MCP requests in flight | Half the REST slots, setting | No change | The REST slots | None |
| Database connections per process | 10, setting | 25 | The database's own limit | Startup check against replicas and builders |
| Existing findings read to detect duplicates | 50,000 per rule, fixed | No limit | No limit | Replace the read with a database lookup |
| Automatic retries when another writer wins | 3, fixed | 10, with a short random delay | 50 | None |

More database connections per process can exhaust PostgreSQL in a large
cluster. Use the [pool calculation](../../server/docs/ops/clustering.md#pool-math)
before changing the default for an existing deployment.

## Limits that stay

Some small numbers protect the deployment or record a decision. Do not raise
them as part of this work.

- **Security.** The 24-hour maximum token lifetime, console session limits,
  TLS handshake limits, the size of signed documents and identity responses.
- **Agent choice.** At most [seven MCP tools per listing](core.md#decisions).
- **Paid retries.** Automatic retries and correction attempts for model calls.
- **Identifiers and error text.** Name, path and message lengths. Long values
  here add risk and no capability.
- **Experimental contracts.** Platform authority and action records, whose
  sizes are part of a candidate contract.
- **Privacy.** The 32 KiB of each request and response body kept for the
  interaction audit. It is already a setting, and raising it stores more
  personal data.

## Work units

| Unit | What | Components | Size | Depends on |
|---|---|---|---|---|
| SL1 | One typed table of limits, `GET /v1/limits`, clear refusals, refusal counters and the console view | Server, clients | M | Architecture Server 5; [quotas](operations.md#rate-limits-and-quotas-per-tenant-and-application) for tenant values |
| SL2 | Authenticate before reading large bodies, and a per-process memory budget | Server | M | SL1 |
| SL3 | Streaming source and evidence storage, larger uploads, bulk manifests in parts | Server, clients | L | SL2; architecture Server 2 |
| SL4 | Larger documents: extraction, OCR, spreadsheets, Word files and the reuse cache | Server | L | SL2 |
| SL5 | Larger questions, context, answers and citations, with frozen evaluation | Server, clients | M | SL1 |
| SL6 | Larger evidence, MCP and report pages | Server, Matrix, clients | M | SL1, SL2; UX11 |
| SL7 | Build and vocabulary limits | Server | M | SL1, SL2 |
| SL8 | Load tests at the new defaults and ceilings, and published sizing | Server | M | SL2–SL7; [SC12](scaling.md#proposed-scaling-work) |

**Recommended order.** Build SL1 and SL2 first. SL5 comes next, because it has
the most visible benefit and needs little new storage work. Then SL6, SL4,
SL3 and SL7. A limit's new ceiling ships only after its SL8 test passes.

The [release plan](PRIORITIES.md) places SL1, SL2, SL5 and SL6 in release
1.7.1, SL7 in release 1.7.2, and SL3, SL4 and SL8 in release 1.7.3. Releases 1.7.1
and 1.7.2 therefore ship the new defaults, except for the three shared
[direct build limits](#index-builds). Values above the proposed defaults open in 1.7.3, when
the SL8 load test has passed. Tenant quotas arrive in release 1.7.2 and then supply the tenant values
in the limits table.

## Acceptance

- Each limit works at its default and at its ceiling, and is refused cleanly
  one unit above. The refusal names the limit.
- `GET /v1/limits`, the console, the documentation and the enforced value
  agree. A test fails when a new fixed limit is added outside the table.
- An unauthenticated caller cannot cause a large body to be read.
- With many large requests at once, a process stays inside its memory budget,
  refuses the rest and keeps answering health checks and small requests.
- One tenant working at its limits does not slow another tenant beyond the
  target set for the test.
- An interrupted large upload leaves nothing readable, and a retry succeeds.
- An upgraded deployment makes the same paid calls and keeps the same
  extraction identities until an administrator accepts the new defaults.
- A cluster with old and new replicas does not store a value that an old
  replica cannot use. A larger value inside one request needs no such check:
  an old replica refuses it, and the
  [upgrade order](../../server/docs/api/rest.md#upgrading-request-limits) applies.

## Decisions needed

1. **Defaults at upgrade.** Recommendation: raise automatically only the limits
   that decide whether a request is accepted. Offer the rest for review.
2. **Who may raise a limit.** Recommendation: the deployment operator sets the
   maximum, and tenant administrators choose values up to it.
3. **PostgreSQL as a document store.** Recommendation: keep 256 MiB per file
   there and direct larger files to object storage, unless customers ask for
   storage in parts.
4. **Model context window.** Whether Server learns each model's window from
   its provider configuration or refuses only when the provider does.
   Recommendation: record it in the configuration.
5. **Which customer sizes to test first.** Choose real document, workbook and
   evidence sizes before SL8, so the published numbers mean something.

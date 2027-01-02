# Document intelligence: the escalation path

Server reads the text layer in a PDF. It does not recognize text in
page images locally. A scanned court filing without a text layer can
therefore appear in a collection with `extraction_status = 'empty'`
and contribute no searchable text.

A **document intelligence** provider is the escalation for exactly those
documents: a hosted or on-premises analyzer that reads what local extraction
could not.

## It is off by default. That is deliberate.

`MUNARIUM_DOCINTEL` defaults to `none`, and `none` is a *complete* configuration,
not a degraded one. Four reasons, in the order they matter:

**1. It costs money per page.** Local extraction is free and runs on every
source in every build. A hosted analyzer bills per page — roughly $1.50 per
1,000 pages for Azure's `prebuilt-read`. A default that silently enables it is
a default that hands somebody a bill they did not choose. Cheap is not free,
and "cheap per page" times "a 66,000-document corpus" is a real number.

**2. It sends your documents to a third party.** Every call ships the document
outside the cluster. For a data room under NDA, a patient record, or anything
with a residency obligation, that is a decision a human makes once, in writing
— not something a framework default makes on their behalf. The rest of this
system is built so no proprietary service is required in the path; this is the
one place that would quietly stop being true.

**3. It is the only non-deterministic step.** Everything else in the index
pipeline is reproducible from bytes: the chunker is versioned, the embedder is
a hash function, extraction is a parser. A hosted model can change its output
under a fixed input when the vendor ships an update. That is why providers
report a `provider_fingerprint` pinning model and API version — and why this
capability is opt-in rather than ambient.

**4. Nothing should require it.** Every test, `docker compose up`, and CI run
with no provider configured. If the default were "on", the offline path would
rot the first week nobody exercised it.

**Turn it on where the corpus genuinely includes scanned filings** — a
collection of a few hundred court filings, for instance, is largely PDFs
without a text layer. That is the opt-in working as intended: an environment that needs it
says so in its own deployment configuration (the chart's `docIntel.provider` /
`docIntel.endpoint`, or the example AKS module's `doc_intel_endpoint` /
`doc_intel_id`).

## What it costs to leave on

Billing is per page analyzed, with no standing charge — an idle resource
costs nothing. The escalation only fires for documents local
extraction could not read, so the bill tracks *scans*, not corpus size. A
corpus of clean markdown costs nothing no matter how large.

Bound it anyway:

| Var | Default | Purpose |
|---|---|---|
| `MUNARIUM_DOCINTEL_MAX_BYTES` | `104857600` | refuse oversized documents locally instead of paying latency for a service-side rejection |
| `MUNARIUM_DOCINTEL_TIMEOUT_SECS` | `180` | wall-clock ceiling per document, polling included |

## One resource can serve several environments

A Document Intelligence resource holds no per-environment state — a request
carries its own document and the answer comes straight back — so there is
nothing to isolate, and several environments can share one: one endpoint to
grant, one quota to watch, and one line on the bill.

Disable local auth on the resource so the only credential is a managed
identity, and grant each environment's identity the `Cognitive Services User`
role (the example AKS module does exactly this when `doc_intel_id` is set).
No key then exists to rotate or leak.

## How the escalation actually runs

```
build index
  └─ for each source
       ├─ local extraction (free, deterministic, always)
       │    ok      → index the text, method = docx | pdf-text | text
       │    empty   ↓
       │    failed  ↓
       └─ document intelligence (only if configured AND supports the type)
            text    → index the provider's text, method = ocr, fingerprint recorded
            empty   → keep the local result; the service read it and found nothing
            error   → keep the local result; log it and CONTINUE
```

Three properties worth stating plainly:

- **The provider is never asked about documents local extraction handled.**
  Markdown, DOCX and text-layer PDFs never reach it, so they never cost
  anything. The trait's `supports()` is honoured too — declining a media type
  means the caller skips you rather than paying for a guaranteed empty answer.
- **A provider outage degrades the index; it never fails the build.** The local
  result stands and the run continues, mirroring the batch-ingest rule that one
  bad file never fails the batch.
- **OCR'd text is marked as such.** `extraction_method = 'ocr'` on the source
  row, because an OCR'd document and a real text layer are not equivalent
  evidence, and anything reasoning over citations deserves to know which it got.

## Adding another provider

The seam is [`munarium_core::docintel::DocumentIntelligence`](../../src/munarium-core/src/docintel.rs).
Nothing above it knows which provider is configured. To add AWS Textract,
Google Document AI, or an on-premises engine:

**1. New crate `munarium-docintel-<name>`**, depending only on `munarium-core` and an
HTTP client. Use `munarium-docintel-az` as the shape: hand-rolled
REST over the workspace's rustls `reqwest`, no vendor SDK. That is not
stylistic — the image is a static musl binary on distroless, so an SDK that
binds native libraries cannot link, and every added crate must clear
`cargo deny` on licenses, advisories, and bans.

```rust
#[async_trait]
impl DocumentIntelligence for MyProvider {
    fn supports(&self, media_type: &str) -> bool { /* decline honestly */ }
    fn id(&self) -> &'static str { "my-provider" }
    async fn analyze(&self, media_type: &str, bytes: &[u8]) -> Result<AnalyzedDocument> { … }
}
```

**2. Meet the four obligations** documented on the trait: decline media types
you cannot handle; return `AnalyzedDocument::empty()` rather than an error when
the service genuinely found nothing (those lead to different operator actions);
bound yourself with a page cap and a timeout; and put no credential in
`provider_fingerprint`, which lands in stored metadata.

**3. Add a config arm.** One match arm in `doc_intel_from_env()`
([config.rs](../../src/munarium-server/src/config.rs)) and one in
`build_doc_intel()` ([state.rs](../../src/munarium-server/src/state.rs)).
Follow the existing shape: fail closed on missing required settings, and
resolve any credential through the `CredentialRef` seam (an env-var name, or
`file:/path` for a mounted secret) rather than taking the secret inline.

**4. On-premises engines need no network exception.** The trait says nothing
about HTTP. A provider wrapping a local service on `http://ocr.internal:8080`,
or an in-process engine, implements the same interface — and for an air-gapped
deployment that is the *point*: the escalation stays available while reason
(2) above stops applying.

**5. Environments opt in individually.** Adding a provider to the codebase
changes no environment's behavior. `MUNARIUM_DOCINTEL` stays `none` until a
deployment sets it, which is the property that makes shipping more providers
safe.

## Configuration reference

| Var | Default | Notes |
|---|---|---|
| `MUNARIUM_DOCINTEL` | `none` | `none` \| `azure`. Other providers extend this. |
| `MUNARIUM_DOCINTEL_ENDPOINT` | — | **required** when a provider is selected (fails closed) |
| `MUNARIUM_DOCINTEL_AUTH` | `managed_identity` | `managed_identity` (no secret exists) \| `key` |
| `MUNARIUM_DOCINTEL_KEY_REF` | — | required under `key`: an env-var name, or `file:/path` |
| `MUNARIUM_DOCINTEL_MODEL` | `prebuilt-read` | OCR + layout; the cheapest model that does this job |
| `MUNARIUM_DOCINTEL_MAX_BYTES` | `104857600` | refuse oversized documents before the call |
| `MUNARIUM_DOCINTEL_TIMEOUT_SECS` | `180` | per-document wall clock |

Enabling a provider without its endpoint is a **startup error**, not a warning.
A silently-disabled escalation looks exactly like "this corpus has no text",
which is the failure mode hardest to notice.

## Exact-span extraction

Shapes using `exact@1` can index UTF-8 CSV with or without a BOM. CSV
supports quoted commas, escaped quotes and quoted line breaks.

XLSX, XLS and ODS extraction requires 64-bit Linux and
`MUNARIUM_PDF_EXTRACTION=isolated`. Workbooks share the PDF child role, OS
memory and CPU limits, wall-clock deadline and admission pool. The output
cap includes text and cell coordinates. The default `inline` setting and
platforms without OS limits report `spreadsheet_isolation_unavailable` for
workbooks. Location coverage uses `spreadsheet_over_budget` when a limit
is exceeded, `spreadsheet_isolation_failed` when the child fails,
`spreadsheet_deferred` when the admission wait expires, and
`spreadsheet_cancelled` when extraction is cancelled.

The worker reads XLSX cells, XLS records and ODS rows without allocating
the empty grid. It checks the combined used area across sheets and counts
cell records, including records with duplicate positions. The limits are:

| Limit | Maximum |
|---|---:|
| `workbook.cells` | 10,000,000 cells |
| `workbook.text_bytes` | 64 MiB of flattened text including separators |
| `workbook.xls_bytes` | 128 MiB per XLS file or workbook stream |
| `workbook.archive_bytes` | 1 GiB across unpacked XLSX or ODS archive entries |

A stored input above 256 MiB also needs [room for itself](../ops/admission.md#large-documents)
in the memory pool. The worker
checks declared and observed dimensions. A workbook over a bound reports
`spreadsheet_grid_limit` with the limit name and received size. XLSX
rejects duplicate sheet targets and budgets worksheet XML reads across
preflight, extraction and recovery. Empty cells contribute no text.
Formulas cite their stored value and report a missing cache as a gap. If
XLSX formula metadata fails, the reader skips the tail of the failing
column. Recovered values from other columns have an unknown formula kind.

The text and nonempty cell bounds also apply to CSV. The child memory
and output limits can be reached first for isolated workbooks.
For example, ten million populated cells require at least 180 million
bytes for the frame's cell records alone. A sparse grid of the same area
can fit in a much smaller frame. Each nonempty cell creates at least one chunk, so a large
sheet can multiply chunk counts and embedding work. The locator identifies
one cell at a time. Multi-cell range locators are unavailable.

Before parsing a spreadsheet, Server reserves working memory from the
[process pool](../ops/admission.md). A workbook takes a worker slot first,
then waits for memory within the same queue wait (120 seconds by default).
CSV uses the same memory wait without a child. A waiting extraction holds
no partial reservation. Cancellation ends the wait. On timeout, Server
defers the document without calling a paid provider.

With a 1 GiB pool and the previous worker settings, an isolated workbook
reserves the input size plus 640 MiB for the child and response buffers.
It first exceeds the pool at 402,653,185 input bytes. On a 64-bit server
CSV reserves the input size, up to three times 64 MiB for text and space
for up to ten million cell coordinates. It first exceeds the pool at
392,415,233 input bytes. Both thresholds exceed the 256 MiB upload limit.
With the larger worker limits an isolated workbook reserves 2,560 MiB
plus the input. A 1 GiB pool therefore selects the smaller defaults
[described below](#isolated-pdf-extraction). Explicit worker limits can
still exceed the pool. CSV uses the same reservation as before.
If the reservation exceeds the entire pool, Server immediately reports
`request.memory_bytes` with the required and configured byte counts.
Reduce the document size or worker limits, or increase
`MUNARIUM_REQUEST_MEMORY_BYTES` within the host's available memory.

**Before a rolling upgrade**, restrict submissions and rebuilds to the old
bounds of 1,000,000 cells, 32 MiB per XLS file or stream and 128 MiB
unpacked per archive. Inputs within those bounds may proceed during the
rollout. If you cannot enforce the old bounds, pause workbook builds and
hold new workbook submissions.

Before replacing a binary, stop any workbook extraction still running on
that replica or worker. Restart interrupted extractions and resume larger
inputs only after every serving replica and build worker runs the upgraded
version. Apply the same restrictions before rolling back. Existing index
versions and matching cache entries remain reusable. The change does not
enable paid OCR.

Both local PDF text-layer extractors process pages independently in this
profile. A blank page preserves its original page number and contributes
an extraction gap. The isolated worker's configured output bound also
limits the page coordinates returned with its text. Line rectangles use what
remains of that bound. If they do not fit, the document keeps its text and
pages, and its citations say `too_many_lines`. Legacy extraction
keeps its existing PDF normalization. The library's raster OCR profile reports
coverage as incomplete because it returns coordinates only for pages that
yield text. Provider-extracted text supplies global text offsets when its
page boundaries are unknown.
[Citation locators](../reference/citation-locators.md#enable-exact-document-locators)

## Large document jobs

Use a [queued index build](datastore.md#progress-and-event-history) for
long extractions. Follow source progress with
`GET /v1/index-build-jobs/{job_id}/progress` and request cancellation with
`POST /v1/index-build-jobs/{job_id}/cancel`. Cancelling stops admission,
signals the parser and prevents publication of the cancelled build.
After worker adoption, if PDF parsing fails after a completed page,
the local parser keeps the completed text, logs the first unread page
and marks located results partial. Before adoption it reports the page
and retains the previous failure and provider fallback decision. Partial results are excluded from extraction reuse. A killed
worker cannot return pages. Its failure names the exhausted budget or
the isolation failure.

Word extraction streams `word/document.xml` and checks the declared and
observed length against `docx.xml_bytes` (512 MiB). The memory reservation
includes the input plus six times the declared XML size for buffers,
paragraphs and output. Allow 3,328 MiB for a 256 MiB input with a full
512 MiB XML body. Until all replicas and build workers are upgraded,
keep Word bodies at or below 128 MiB. Stop ongoing jobs before replacing
their binary and restart interrupted jobs after the upgrade.

Server does not load local OCR models. The `ocr.pages` row in the console
and `GET /v1/limits` describes the optional `munarium-extract` library
profile. It has no effect on Server extraction or paid provider limits.

Library callers can enable the `ocr` feature for TIFF, PNG and JPEG
images. It does not rasterize PDFs. Supply local models and pass the
deployment's `larger_workers` flag to `OcrExtractor::for_deployment` for
a limit of 50 pages before adoption or 1,000 afterwards. Pass the process
pool, cancellation token and a progress callback to `run_job`. A later
page error preserves earlier text and identifies the missing pages.

## Isolated PDF extraction

Local PDF extraction (`pdf-text@1`) runs in the server process with no time,
memory or output bound. `MUNARIUM_PDF_EXTRACTION=isolated` opts into running the
PDF parser in a child process. On 64-bit Linux, the same setting enables
`exact@1` workbook extraction through that worker. The default `inline`
setting keeps in-process PDF extraction and skips workbooks with a coverage
gap. [Isolated worker design](../design/airk-analysis.md#r3)

- The server re-executes its own binary with a private role argument and an
  empty environment. No shell and no extra file is involved, so the distroless
  image needs nothing new.
- Memory and CPU are enforced by the operating system on 64-bit Linux, the
  only production platform: before it reads the document the child marks
  itself non-dumpable and applies `setrlimit` to itself (address space, CPU
  time, no core file; through the pinned `rlimit` crate and rustix), and the
  identity records `os=rlimit`. Non-dumpable matters because a host whose
  `core_pattern` pipes dumps to a handler (systemd-coredump, apport, a crash
  collector) receives the whole address space despite `RLIMIT_CORE=0`, and a
  child that reaches its memory limit aborts. Windows and
  other builds are for development and testing only. Their isolated worker
  serves PDFs with a wall-clock deadline, output cap, input-size check and
  admission cap. The identity records `os=none` because the OS memory and CPU
  limits are unavailable on those platforms. The extraction crate contains
  no `unsafe` code on any platform.
- The parent enforces the wall-clock deadline and the output cap, and kills and
  reaps the child on timeout, on overflow and when the build is cancelled. A
  queued direct build also kills it when its job is cancelled or loses its
  lease, through the worker's stop signal (ClearView R6); the in-process
  `inline` parser cannot be stopped that way and runs to its end.
- At most `MUNARIUM_PDF_EXTRACTION_CONCURRENCY` children run per process, in
  arrival order. A document that waits longer than
  `MUNARIUM_PDF_EXTRACTION_QUEUE_SECS` is not parsed.

| Var | Default | Notes |
|---|---|---|
| `MUNARIUM_PDF_EXTRACTION` | `inline` | `inline` runs PDF extraction in process. `isolated` uses the child worker for PDFs and enables `exact@1` workbook extraction on 64-bit Linux. Other values are startup errors. |
| `MUNARIUM_PDF_EXTRACTION_MEMORY_MIB` | `2048` | child memory limit: address space on Linux, including the mapped binary; not enforced by development builds on other platforms beyond refusing a larger input |
| `MUNARIUM_PDF_EXTRACTION_CPU_SECS` | `300` | child CPU time (user and system) on Linux; not enforced on other platforms |
| `MUNARIUM_PDF_EXTRACTION_TIMEOUT_SECS` | `600` | wall clock from spawn to exit |
| `MUNARIUM_PDF_EXTRACTION_MAX_OUTPUT_MIB` | `256` | PDF text limit with a framing allowance, or the complete workbook response limit |
| `MUNARIUM_PDF_EXTRACTION_CONCURRENCY` | up to 16 | children per process (1–64), shared by PDF and workbook extraction |
| `MUNARIUM_PDF_EXTRACTION_QUEUE_SECS` | `120` | admission wait before a document is deferred |
| `MUNARIUM_PDF_EXTRACTION_ESCALATE_OVER_BUDGET` | `false` | `true` \| `false`; whether an over-budget document may escalate to document intelligence (see below) |
| `MUNARIUM_PDF_EXTRACTION_DEFERRED` | `skip` | `skip` \| `fail`; what a build does with a deferred document (see below) |

The bounds and both policies are read only under `isolated`; an invalid value
is a startup error. The default concurrency uses one slot per available
CPU, up to 16 and the number of full-size uploads the pool can hold.
A smaller pool still has one slot for checking actual document sizes.
On fresh databases and after worker adoption, Server checks at startup
whether the pool can admit one full 256 MiB PDF with the proposed limits.
The larger defaults above require 2,816 MiB plus 8 KiB in total. Below
that threshold, the worker defaults to 512 MiB of memory, 30 CPU seconds,
60 seconds elapsed and 64 MiB of output. Each explicit worker setting
still wins, even if the resulting job cannot fit. The 1 GiB fallback
pool fits one full job with the smaller defaults.

Check **Stored records** in the console for this process's running limits
and slots. Changing the pool and restarting can select different limits.
The extraction identity includes all four limits, so a subsequent build
with different limits cannot reuse the old identity. Existing indexes
stay available. A temporary shortage waits within the queue deadline.
A reservation above the whole pool reports `request.memory_bytes`
immediately.

**Before upgrading**, check `MUNARIUM_REQUEST_MEMORY_BYTES` even if you
plan to keep the previous worker settings. Isolated PDFs and Word files
now reserve process memory before extraction. With the previous defaults
each isolated PDF needs 640 MiB plus 8 KiB and the input size. A 1 GiB
pool can run only one of the two previous workers at a time. Each Word
file needs its input size plus six times the declared XML size. A document
that cannot fit even in the entire configured pool is deferred immediately.
The default `MUNARIUM_PDF_EXTRACTION_DEFERRED=skip` leaves that document
out of the index. Increase the pool within the host's available memory or
choose `fail` to stop the build instead of publishing an incomplete index.

**Check the pool at startup.** In each process's info log, find
`Document memory in bytes`. The `pool` field gives the process limit.
The other fields give the reservation in bytes and how many jobs of
that kind fit if the pool is otherwise empty. These counts are separate.
They do not account for contention, other build stages or worker slots.

| Job | Reservation and count fields | Full job with larger defaults |
| --- | --- | --- |
| Isolated workbook on 64-bit Linux | `workbook`, `workbook_jobs` | 2,816 MiB |
| Isolated PDF | `pdf`, `pdf_jobs` | 2,816 MiB plus 8 KiB |
| Word document | `word`, `word_jobs` | 3,328 MiB |
| Extraction cache read | `cache_hit`, `cache_hits` | 768 MiB |

The first three examples include a 256 MiB input. The Word example
allows 512 MiB of XML. The cache example allows 128 MiB of text and
16 MiB of coordinates. The log uses the running limits, omits disabled
worker types and shows whether the cache is used (`reuse`). Under
`skip`, a warning names each enabled kind whose full reservation exceeds
the pool, with `required` and `pool` in bytes. For example, with no
overrides a fresh 1 GiB process warns for Word alone. Smaller files can
still fit. A warning does not establish that a build skipped a document.

**Upgrade.** Migration 0125 keeps the [previous profile](../design/pdf-isolation-measurements.md)
on databases with existing collections, sources, versions or cache rows.
The prior defaults are 512 MiB, 30 CPU seconds, 60 seconds elapsed, 64 MiB
of output and two workers. Existing environment overrides still apply.
Keep these bounds during rollout. A fresh database enables the startup
check above immediately. On an existing database, follow the
[operator review procedure](#review-document-defaults) for `larger_workers`.
The [cache choice](datastore.md#choose-extraction-cache-sizes) is independent.

The PDF worker's response limit adds 4 KiB to the configured output cap for
framing. The workbook response must fit within the configured cap, including
text, cell coordinates and framing.

**Identity.** The profile's extractor identity is
`pdf-text-isolated@1{os=…;mem_bytes=…;cpu_s=…;wall_ms=…;out_bytes=…}`, so the
extractor-set identity becomes
`extract@1[docx@1,pdf-text-isolated@1{…}]`. Successful PDF text is
byte-identical to `pdf-text@1`. The worker limits affect which documents
succeed. Existing indexes keep serving until a rebuild is verified and
activated. Rebuilds with `inline` keep the v1.4 identity. Concurrency and
the queue wait are scheduling settings
and are not part of the identity.

**Extraction status.** The worker reports the following outcomes in
`sources.extraction_status` and the build log.

| Status | Class in the log | Meaning | Escalates to document intelligence? |
|---|---|---|---|
| `failed` | `parser_failed` | the parser rejected or crashed on the document | yes, under the existing rules |
| `over_budget` | `over_budget` (with `input`, `memory`, `cpu`, `wall_clock` or `output`) | the document exceeded a bound | **no** by default; yes, under the existing rules, with `MUNARIUM_PDF_EXTRACTION_ESCALATE_OVER_BUDGET=true` |
| `deferred` | `deferred` | no slot within the queue wait; never parsed | **no** |
| `cancelled` | `cancelled` | the build stopped first; the child was killed | **no** |
| `failed` | `isolation_failed` | the child could not be started or confined | **no** |

The escalation rules themselves are unchanged: a provider must be configured,
must accept the media type, and its own `MUNARIUM_DOCINTEL_MAX_BYTES` and
timeout apply. v1.4 escalates any PDF local extraction could not read, so a
parser failure keeps escalating exactly as a v1.4 `failed` result would. An
over-budget document does not escalate unless
`MUNARIUM_PDF_EXTRACTION_ESCALATE_OVER_BUDGET=true`: a document too large or
too slow for the local budget is the one most likely to be expensive to
analyze. When a configured provider would otherwise have been called, the build
logs the refusal at warn level with the bound (`budget=` and the limit), never
the document's text. Work that was never attempted locally does not escalate
under either setting: paying for a document because the local queue was busy,
or because the deployment cannot start its child, would turn congestion or
misconfiguration into cost. The over-budget escalation setting applies to
isolated worker results.

**Deferred documents.** With `MUNARIUM_PDF_EXTRACTION_DEFERRED=skip` (the
default) a build continues without a deferred document, records it `deferred`
on its source and logs at warn level how many documents it skipped. A rebuild
picks them up: a version that skipped deferred documents lists them in its
manifest (`deferred_sources`), so a rebuild of the same inputs builds a new
version instead of reusing it, and a queued direct build's version id already
covers each source's outcome. With `fail`, the first deferred document fails
the build before publication. The error is `extraction-deferred` (HTTP 429,
gRPC `RESOURCE_EXHAUSTED`), with guidance to retry when extraction capacity
returns. It names no document. A queued build job records
[`extraction_deferred`](../api/errors.md#job-failure-extraction_deferred).
Neither policy is part of the identity.

Open **Build jobs** in the console and select the job. Each listed
version shows its deferred document count when available. Even a
successful build can have omissions. Check the worker logs for the
cause. Wait for capacity or adjust the worker limits or process pool
and restart affected processes. Rebuild with the same inputs, check
that the new version has no omissions, then verify and activate it.
An earlier version stays unchanged.

## Review document defaults

Both choices affect every tenant in the PostgreSQL database and are
**one-way**. The console's Stored records page shows the stored and running
flags and which live processes need a restart. Only a database operator
can review deployment totals or accept a switch. The operator command uses
the Server database credential. It has no tenant session or HTTP endpoint.

1. Upgrade all serving replicas and builders. Check that migration 0128 has
   run. Use the same deployment environment and database as Server. Set
   `--expected-replicas` to the total number of processes, including builders.
   Every live heartbeat must report document support, the
   running choices and a process pool. A missing process, an extra process,
   one that stopped reporting
   [without signing off](../ops/clustering.md#replicas-that-stop-or-lose-contact)
   or another live environment sharing this database prevents acceptance.
   Worker adoption also requires a consistent proposed PDF identity across
   live processes. If the profiles differ, check worker overrides and
   concurrency before requesting another preview.
2. Run a preview for one switch. For the cache, substitute `larger_cache`
   in **both** commands. This example has three processes.

   ```console
   munarium-server document-defaults preview --switch larger_workers --expected-replicas 3
   ```

3. Read `effect`, including the per-process pool and the refusal list.
   Let running builds finish before accepting worker changes. The command
   names each running job by tenant and job ID. A synchronous build or
   a claim in progress can also prevent the change. Cache adoption can
   proceed during builds.
4. Copy the preview's `review` value in place of `DIGEST`. Supply a
   non-sensitive operator label. The database stores this self-reported
   label separately from the database role, along with the time, digest
   and reviewed effect in `document_defaults_history`.

   ```console
   munarium-server document-defaults accept --switch larger_workers --expected-replicas 3 --review DIGEST --actor shift-lead
   ```

5. Restart each replica and builder to load the choice. A process still
   using the previous worker settings serves existing indexes but cannot
   start new extraction builds or claim queued jobs. A restarted builder
   can claim them. Check the running flags again. Neither acceptance
   starts a build, calls a provider or changes a stored index.

### Read the preview

The worker estimate assumes a full next build of the active collections
whose current index uses the previous PDF identity. The command compares
the running and proposed profiles reported by the processes, including
environment overrides and, when reuse is enabled, the worker slot count.
Inline PDF keeps its identity. The preview lists active collections with
no active index separately. They have no active identity to compare.
A source bound to two affected collections counts twice. Bytes are the
sum of the current source lengths for those bindings. Denied sources are excluded. Actual
reuse, changes to the inputs and future provider charges can change what
a build does. Missing identity evidence makes the estimate `unknown`.
An older index without a comparable identity does not prevent adoption.
Accepting that preview records the unknown estimate. A missing live
capability or memory report still prevents adoption.

`recorded_ocr` counts current source records marked OCR. A provider
can charge for an empty result without leaving that marker. The paid
count is therefore unknown when documents could be extracted again.
Cache acceptance changes no extraction identity. Its storage figure is
an upper bound for one new eligible revision per current PostgreSQL
binding. The extra allowance is 127 MiB per revision. Historical revisions
can accumulate independently.

For an isolated worker, the reported reservation covers one maximum-size
upload, the child and its response buffers under the proposed limits. A
smaller process pool blocks worker adoption. Inline PDF needs no isolated
slot. The cache comparison uses the full read reservation of 768 MiB.
A smaller pool can still admit smaller entries.

Each review reads a repeatable snapshot of metadata. On a large database
allow time for joins over current bindings and grouping by collection.
It reads no source or cache bodies and lets uploads continue. The command
checks the fleet and build state again before writing. The digest covers
the switch, both stored flags, the displayed counts and unknowns, and
the fleet and its memory settings. All figures must match exactly.
Heartbeat renewal times and changes to source revisions that leave the
effect unchanged do not invalidate it. Uploads after the snapshot can
affect a later build.

A refusal exits with status 3 and includes a fresh preview. Review it
before trying again. Status 0 means the requested operation succeeded,
1 means a database failure and 2 means a usage or configuration error.
A PostgreSQL Server binary missing migration 0128 stops at startup with
SQLx `VersionMissing` before reading an entry. Already-running processes
do not rerun migrations, which is why the command checks live heartbeats.
Keep a compatible backup before upgrading. Neither switch can be reset
by the command.

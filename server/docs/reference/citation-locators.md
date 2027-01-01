<!-- SPDX-License-Identifier: Apache-2.0 -->
# Citation locators

A citation can identify an indexed chunk, quote text in it or name a row in a
sealed result. Display the precision the response supplies and leave finer
positions unknown. Document index builds can opt into `exact@1` for citations
that preserve format-specific coordinates.
[Document file references](../guides/collection-vocabularies.md#mapping-references-to-original-files) ·
[Model evidence](../concepts/model-evidence.md) · [Matrix publisher pin](../../src/munarium-core/src/matrix_pin.rs)

## Current precision by surface

| Surface | What a reference resolves to | Where precision ends |
|---|---|---|
| Native document search, including vocabulary-aware search | The response envelope identifies the index version. A hit carries chunk ID, source ID, logical path, indexed source hash and optional location metadata. PostgreSQL records the metadata for the pinned chunk. Both direct and mirrored Datastore builds carry it into their artifacts. [Search hit type](../../src/munarium-core/src/retrieval.rs) · [PostgreSQL provenance](../../src/munarium-retrieval-pg/src/provenance.rs) · [Direct build](../../src/munarium-retrieval/src/direct.rs) · [Mirror export](../../src/munarium-retrieval-pg/src/export.rs) · [Mirror build](../../src/munarium-retrieval/src/mirror.rs) | A chunk ordinal identifies a chunk within the pinned index. A missing or null location leaves offsets and page or paragraph positions unknown. |
| Checked answers and governed collection queries (`/v1.2/answers`, `/v1.2/query` and their named gRPC operations) | A citation supplies an exact quote checked against the cited passage. Its reference supplies the pinned collection/index, source identity, indexed hash, chunk ID and optional **chunk** location. [Answer validation and reference type](../../src/munarium-server/src/answers_api.rs) · [Collection query](../../src/munarium-server/src/query_api.rs) · [API and file references](../guides/collection-vocabularies.md) | Neither the position of a claim within the generated answer nor the position of a particular quote occurrence within the source is returned. A repeated quote can match multiple positions in a cited passage. |
| Runbook session turns and transcripts | The document citation label is `collection/chunk_id`. The turn records chunk text, source ID, path and indexed hash, with per-collection retrieval envelopes. Runbooks can request quote and citation checks against the content served to the turn. [Session turn producer](../../src/munarium-server/src/sessions_api.rs) · [Model evidence](../concepts/model-evidence.md) · [Citation checks](../../src/munarium-server/src/verification.rs) | The public turn-hit projection omits search-hit location metadata. A turn can identify the chunk without returning extracted offsets or coordinates in the answer. |
| Sealed structured evidence | Matrix defines row identity from declared keys or a declared positional rule and assigns stable column IDs within the contract. The sealed manifest identifies the artifact and typed columns. Session citations and typed assertions use `evidence/<id>#<row_id>` to identify a served row. [Matrix result types](https://github.com/iokaio/munarium/blob/main/matrix/src/munarium-matrix-core/src/result.rs) · [Matrix sealer](https://github.com/iokaio/munarium/blob/main/matrix/src/munarium-matrix-workers/src/evidence.rs) | The public citation label has row precision. For an assertion with one row reference, Server checks for a verbatim match in any cell of that row after trimming surrounding whitespace. Assertions have no column binding. For multi-row derivations, Server validates the row references only. Arithmetic verification is unavailable. The Server row reader pages canonical CSV by zero-based position in the sealed artifact, which is distinct from a keyed row ID. Parquet is replayed byte-for-byte and has no row decoding on that route. A truncated result covers only the retained rows. [Server citation and assertion checks](../../src/munarium-server/src/verification.rs) · [Server row reader](../../src/munarium-server/src/evidence_routes.rs) · [Matrix coverage rules](https://github.com/iokaio/munarium/blob/main/matrix/docs/concepts/architecture.md#seven-guarantees) |
| MCP | Server's `search`, `ask`, and session and evidence tools inherit the precision of their native results or bounded projections. A keyed recovery receipt carries outcome identifiers. Matrix's separate MCP profile exposes its sealed evidence ID and rows. [Server tool catalog and results](../ops/mcp.md#tools) · [Server recovery receipts](../ops/mcp.md#interrupted-calls-and-operation-keys-53) · [Matrix MCP implementation](https://github.com/iokaio/munarium/blob/main/matrix/src/munarium-matrix-server/src/mcp.rs) | A recovery receipt carries no cited text or new locator. Apply the document, session or sealed-row limits to the underlying result. |

## Open a cited page

[Download the retained version](../api/rest.md#download-an-original) before
navigating to the answer reference's optional `page` (one-based). A single
recorded PDF or OCR page qualifies. Multiple pages, missing spans, a cell
address or a paragraph ordinal alone leave `page` null. The original
`metadata.location` still describes the chunk. A missing or null page or
region means unknown, including on older references.

The optional `region` is a rectangle on that page in points (1/72 inch).
Its `x` and `y` start at the top left of the page media box and increase
rightward and downward. `width` and `height` use the same unit. Current
extractors supply no rectangles. Mapping PDF glyph bounds through text
normalization or paginating an Office document would require a new extraction
profile. Reading a citation never triggers extraction.

## Enable exact document locators

Publish a new shape version with `spec.chunking.strategy: exact@1` and use
that version when building the index. `max_chars` limits the UTF-8 bytes per
chunk. The chunker always keeps a Unicode scalar intact. The shape's
`max_chars` applies to runbook and shape builds. Direct and semantic jobs
record the collection shape's profile at enqueue time, using the job's
explicit `max_chars` when supplied. The located extraction profile is
`located@4`. With the separate `reuse@1` recipe opt-in, a direct build
also records `exact@1` and its effective limit in `BuildSpec.chunker`.
Cached coordinates are rebound to the source path and identity in the new
index. Follow the scope's verification and activation steps to publish new
metadata. [Recipe enrollment](../guides/datastore.md#enroll-builds-in-the-reuse-recipe)

Each chunk is a contiguous slice of the pinned extraction. In
`metadata.location`, `utf8_start` and `utf8_length` use bytes.
`character_start` and `character_length` use Unicode scalar values.
Starts are zero-based and ranges are half-open. These offsets refer to
extracted text, including for documents stored in binary formats.

| Source | Fields in `metadata.location` | What the coordinates count |
|---|---|---|
| DOCX and Markdown | `unit: paragraph`, `numbers` | One-based DOCX extracted paragraphs or Markdown blocks separated by blank lines. A long paragraph can span multiple chunks. |
| Code | `unit: line`, `line`, `numbers` | Inclusive one-based line ranges. `numbers` carries the endpoints. Multiple chunks from a long line share its line number. |
| CSV, XLSX, XLS and ODS | `unit: cell`, `cell` | Sheet name, one-based `row` and `column`, and an A1 `address`. CSV uses the logical sheet name `CSV` and counts records, including multiline quoted fields. |
| PDF text layer and library OCR results with page spans | `unit: page`, `numbers`, `page` | One-based page number and zero-based UTF-8 byte and scalar spans relative to that page's extracted text. |
| Plain text and extraction without format coordinates | `unit: null` | Only the global extracted-text offsets are available. |

The original's indexed hash and source ID pin the file. Workbook cells
report `cell.value_kind` as `literal`, `cached_formula`, or `unknown` when
formula metadata cannot be read. A formula cites its stored cached value.
The extractor skips formulas without cached content
and reports an extraction gap. A spreadsheet citation identifies the cell
even when only part of its extracted value fits in the chunk.
Each nonempty cell contributes at least one chunk. Large sheets can produce
substantially more chunks and embeddings than paragraph indexing. Locators
identify individual cells, including when adjacent cells are indexed.
On 64-bit Linux, `MUNARIUM_PDF_EXTRACTION=isolated` enables workbook
extraction for `exact@1`. Other configurations report a coverage gap for
XLSX, XLS and ODS files.

The chunker omits whitespace-only blocks, separators between extractor
blocks and code line endings between chunks. PDF page coordinates refer to the text
after per-page hard-wrap normalization. Document Intelligence escalation
can recover text without page boundaries. See the extraction profile
for format coverage and limits.
[Extraction guide](../guides/document-intelligence.md#exact-span-extraction)

## Verify locator coverage

The runbook verification result includes `location_coverage` for the pinned
index. Direct and semantic build jobs also record it for `exact@1`. Coverage reports the
intended and recorded sources, extraction gaps, chunks with format
coordinates, and mismatches with the immutable build receipts. Verification
can proceed with incomplete coverage subject to the existing self-probe and
approval rules. If the post-commit coverage read fails, the job result
records `unavailable` and a reason while preserving the build result.
Legacy indexes report `granularity unavailable` in this
check. A legacy hit can still carry its original optional locator.
[PostgreSQL provenance](../../src/munarium-retrieval-pg/src/provenance.rs)

## Interpret a legacy document locator

- An existing `metadata.location` describes a zero-based half-open span in the
  index's **extracted text**. `utf8_start` and `utf8_length` count bytes.
  `character_start` and `character_length` count Unicode scalar values. Byte
  offsets into the original binary, Word page numbers and page geometry remain
  unknown. [Offset and block calculation](../../src/munarium-retrieval-pg/src/provenance.rs)
- Only DOCX extraction and the feature-gated local `OcrExtractor` populate
  `numbers`. DOCX records one-based extracted paragraph numbers with
  `unit: "paragraph"`. Server does not register the local OCR extractor.
  Library callers can use it to record one-based raster page numbers with
  `unit: "page"`. The list contains the blocks that overlap the chunk's span.
  [DOCX extractor](../../src/munarium-extract/src/docx.rs) ·
  [Local OCR extractor](../../src/munarium-extract/src/ocr.rs) ·
  [Extractor feature and registry](../../src/munarium-extract/src/lib.rs)
- When a location is available for inline `PdfTextExtractor`,
  `IsolatedPdfExtractor`, Document Intelligence escalation, or plain or
  caller-extracted text, it carries offsets with `unit: "page"` and an empty
  `numbers` list. Page position is unknown for these paths.
  [Inline PDF extractor](../../src/munarium-extract/src/pdf.rs) ·
  [Isolated PDF extractor](../../src/munarium-extract/src/isolated/mod.rs) ·
  [Document Intelligence escalation](../../src/munarium-retrieval-pg/src/lib.rs) ·
  [Plain text extraction](../../src/munarium-extract/src/lib.rs)
- Preserve the index pin and its extraction identity when reproducing the text.
  `metadata.extraction_method` names the method, while the extractor registry
  identity participates in the index identity. The locator mapper uses ordered
  exact substring matches. If normalization prevents a match it leaves the
  location null and stops mapping later chunks. Older indexes may lack location
  metadata. A rebuild obtains the new index's provenance under its own identity.
  [Extractor identity](../../src/munarium-extract/src/lib.rs) ·
  [Provenance mapping and tests](../../src/munarium-retrieval-pg/src/provenance.rs) ·
  [Legacy file reference behavior](../guides/collection-vocabularies.md#mapping-references-to-original-files)
- For an external archive, resolve a document through the application's immutable
  file mapping. For a governed publication, use its parent collection and
  publication ID to recheck current Server authorization. The application also
  checks its own file permissions and compares the retained original's hash to
  the indexed hash. If the original is denied, absent or replaced, treat it as
  unavailable for that reference. [Original-file resolution](../guides/collection-vocabularies.md#mapping-references-to-original-files)

- Workbook, sheet and cell or range identity are unknown for legacy document
  citations. A flattened CSV or a Matrix row materialized as document text
  supplies text for chunking. Use sealed Matrix results for structured row
  identity. [Extractor registry](../../src/munarium-extract/src/lib.rs) ·
  [Matrix materialization](https://github.com/iokaio/munarium/blob/main/matrix/docs/concepts/architecture.md#three-modes)

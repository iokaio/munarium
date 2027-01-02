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
navigating to the answer reference's optional `page` (one-based). Each
reference to an `exact@1` index also says where the passage stands on that
page, as far as the file records it.

| Field | Meaning |
|---|---|
| `page` | The one page that holds the chunk. Null when it is unknown or the chunk crosses pages. |
| `page_basis` | `document` for a page of a PDF or a scan. `last_saved_layout` for a Word file: the page when the file was last saved. Another program or printer can paginate it differently. |
| `page_missing` | Why `page` is null. |
| `regions` | One rectangle for each cited line, in reading order, at most 200. If the chunk begins or ends within a line, the rectangle covers only the whole words of the chunk. |
| `region` | The one rectangle around all of them. Set only if it contains no text outside the chunk, so it is often null. In tight text, its edge can overlap a neighboring line by up to a quarter of a line. |
| `region_missing` | Why `region` is null. `regions` can still be present. |

Highlight `regions` when it is present. Use `region` only if you can draw a
single rectangle. Never derive a rectangle from a null `region`.

Rectangles are in points (1/72 inch), rounded outward to a tenth. `x` and `y`
start at the top left of the page media box and increase rightward and
downward. `width` and `height` use the same unit. A page with a `UserUnit` is
already converted. The media box is not always what a viewer shows: if the
page has a smaller crop box, subtract the offset of its top left corner.
The height of a line comes from the ascent and descent that its font declares
in the file, or from the published values of the 14 standard PDF fonts.
Programs divide text into lines differently. A line with a formula in
particular can have more or fewer rectangles here than another program shows.

| Format | Page | Rectangle |
|---|---|---|
| PDF with text | Recorded | Measured for each line, with the exceptions below |
| Scan with a hidden text layer | Recorded | Measured where the scanning program placed the hidden text |
| Scan read by the library's OCR profile | Recorded | `not_measured` |
| Text from a document service | `not_measured` | `not_measured` |
| DOCX | At the last save, if the file has page breaks from that save and as many pages as it says it has. Else `not_recorded` or `records_disagree`. | `no_fixed_layout` |
| XLSX, XLS, ODS and CSV | `no_fixed_layout`. The sheet and cell address open the exact place. | `no_fixed_layout` |
| Markdown, code and plain text | `no_fixed_layout` | `no_fixed_layout` |

An Office file stores no position of a line, so no rectangle exists for it.
To cite pages and rectangles of an Office document, save it as PDF in the
program that owns its layout and upload that PDF beside the original.

These reasons also occur in `page_missing` and `region_missing`:

| Reason | Cause |
|---|---|
| `several_pages` | The chunk crosses a page break. |
| `older_extraction` | The index version has no such record. Build it again with `exact@1`. |
| `not_measured` | Server recorded no position, as for text that OCR or a document service returned, or for an index that is not `exact@1`. |
| `no_fixed_layout` | The format has no fixed pages or lines. |
| `not_recorded`, `records_disagree` | A Word file that records no page breaks of its last save, or breaks that do not match its page count. |
| `part_of_line` | The chunk begins or ends within a line and holds no whole word of it, or the places of that line's words are not certain. That line gets no rectangle. Use `regions` for the others. |
| `other_text_inside` | One rectangle would also cover text that is not cited, as in two columns or beside the end of a partly cited line. Use `regions`. |
| `other_text_unplaced` | Some other text of this page has no known place and could lie within the one rectangle. Use `regions`. |
| `rotated_page`, `rotated_text`, `vertical_text` | The page or the line is not upright. |
| `font_metrics_missing` | The file does not give the width or height of the characters. |
| `unsupported_text_operator` | The page shows text with a command that the text reader skips. |
| `readings_differ` | Two readings of the page found different text. Server then trusts no position on it. |
| `text_outside_page` | The text lies outside the page or its crop box, or a drawing command hides it. |
| `clipped_text` | A drawing command hides a part of its text with an outline that is not one upright rectangle. Server cannot say which part. |
| `too_many_lines` | The chunk has more than 200 lines, or the document has more rectangles than its extraction limit allows. |

One uncertain character leaves the whole chunk without a rectangle. A partial
highlight would look complete. Search hits carry the same record as text in
`metadata.location.page`: `lines` holds `x y width height` for each line,
separated by semicolons. References to older index versions keep their fields
and values. Reading a citation never triggers extraction.

## Enable exact document locators

Publish a new shape version with `spec.chunking.strategy: exact@1` and use
that version when building the index. `max_chars` limits the UTF-8 bytes per
chunk. The chunker always keeps a Unicode scalar intact. The shape's
`max_chars` applies to runbook and shape builds. Direct and semantic jobs
record the collection shape's profile at enqueue time, using the job's
explicit `max_chars` when supplied. The located extraction profile is
`located@5`. With the separate `reuse@1` recipe opt-in, a direct build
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
| DOCX and Markdown | `unit: paragraph`, `numbers`, for DOCX also `page` or `page_missing` | One-based DOCX extracted paragraphs or Markdown blocks separated by blank lines. A long paragraph can span multiple chunks. |
| Code | `unit: line`, `line`, `numbers` | Inclusive one-based line ranges. `numbers` carries the endpoints. Multiple chunks from a long line share its line number. |
| CSV, XLSX, XLS and ODS | `unit: cell`, `cell` | Sheet name, one-based `row` and `column`, and an A1 `address`. CSV uses the logical sheet name `CSV` and counts records, including multiline quoted fields. |
| PDF text layer and library OCR results with page spans | `unit: page`, `numbers`, `page` | One-based page number and zero-based UTF-8 byte and scalar spans relative to that page's extracted text. `page.lines` and `page.region_missing` record the rectangles. |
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

## Upgrade an exact index for rectangles

The [update guide](../guides/update-1.6-to-1.7.md#what-happens-to-each-kind-of-data)
says when an index of 1.6 changes and what its first build afterwards does. That
build makes a new version with rectangles and Word pages. Text, chunk boundaries
and chunk IDs stay the same.

That build asks no paid service for work that the previous version holds:

- Text that a document service recovered is taken from the previous version,
  if that version used the same extraction settings and still has its chunks.
  Its references say `not_measured`.
- A semantic index copies the vectors of unchanged chunks from one earlier
  version in the same vector space, the newest one that was in use. This holds
  for every later build too. The endpoint embeds only the other chunks. An index that keeps its
  passages only in the parts has
  [its own rule](../guides/datastore.md#passages-only-in-the-parts-of-an-index).

If you changed extraction settings or removed the previous version, the build
calls the configured services as it does for a new collection.

Until you request that build, a citation into a PDF keeps its page and says
`older_extraction` in `region_missing`. A reference that was returned before
stays as it was.

The builds after that one reuse unchanged documents again.

Rectangles are always recorded for an `exact@1` index of PDFs. They cost:

- **Reading time.** Reading a large PDF takes about twice as long, which is
  about 0.3 ms more for each page on a current workstation core.
- **Storage.** The records of the rectangles are about a third to a half of the
  size of the text.
- **Cache.** With `reuse@1`, an extraction whose coordinates exceed the limit of
  an entry is not cached, and the next build reads the document again.
  Rectangles count toward that limit. By estimate, this concerns PDFs with more
  than about 12 MB of text on a new installation, and of more than about 500
  pages on an updated database until the
  [larger cache](../guides/datastore.md#choose-extraction-cache-sizes) is
  switched on.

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

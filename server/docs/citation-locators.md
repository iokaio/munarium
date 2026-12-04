<!-- SPDX-License-Identifier: Apache-2.0 -->
# Citation locators

A citation can identify an indexed chunk, quote text in it or name a row in a
sealed result. Display the precision the response supplies and leave finer
positions unknown. The current inventory describes the ClearView source at
`1fe76ea` and the public Matrix publisher source at
`0cc2812c555ff4fb730d29810510a453eab9765b`.
[Document file references](guides/collection-vocabularies.md#mapping-references-to-original-files) ·
[Model evidence](model-evidence.md) · [Matrix publisher pin](../src/munarium-core/src/matrix_pin.rs)

## Current precision by surface

| Surface | What a reference resolves to | Where precision ends |
|---|---|---|
| Native document search, including vocabulary-aware search | The response envelope identifies the index version. A hit carries chunk ID, source ID, logical path, indexed source hash and optional location metadata. PostgreSQL records the metadata for the pinned chunk. Both direct and mirrored Datastore builds carry it into their artifacts. [Search hit type](../src/munarium-core/src/retrieval.rs) · [PostgreSQL provenance](../src/munarium-retrieval-pg/src/provenance.rs) · [Direct build](../src/munarium-retrieval/src/direct.rs) · [Mirror export](../src/munarium-retrieval-pg/src/export.rs) · [Mirror build](../src/munarium-retrieval/src/mirror.rs) | A chunk ordinal identifies a chunk within the pinned index. A missing or null location leaves offsets and page or paragraph positions unknown. |
| Checked answers and governed collection queries (`/v1.2/answers`, `/v1.2/query` and their named gRPC operations) | A citation supplies an exact quote checked against the cited passage. Its reference supplies the pinned collection/index, source identity, indexed hash, chunk ID and optional **chunk** location. [Answer validation and reference type](../src/munarium-server/src/answers_api.rs) · [Collection query](../src/munarium-server/src/query_api.rs) · [API and file references](guides/collection-vocabularies.md) | Neither the position of a claim within the generated answer nor the position of a particular quote occurrence within the source is returned. A repeated quote can match multiple positions in a cited passage. |
| Runbook session turns and transcripts | The document citation label is `collection/chunk_id`. The turn records chunk text, source ID, path and indexed hash, with per-collection retrieval envelopes. Runbooks can request quote and citation checks against the content served to the turn. [Session turn producer](../src/munarium-server/src/sessions_api.rs) · [Model evidence](model-evidence.md) · [Citation checks](../src/munarium-server/src/verification.rs) | The public turn-hit projection omits search-hit location metadata. A turn can identify the chunk without returning extracted offsets or coordinates in the answer. |
| Sealed structured evidence | Matrix defines row identity from declared keys or a declared positional rule and assigns stable column IDs within the contract. The sealed manifest identifies the artifact and typed columns. Session citations and typed assertions use `evidence/<id>#<row_id>` to identify a served row. [Matrix result types](https://github.com/iokaio/munarium-matrix/blob/main/src/munarium-matrix-core/src/result.rs) · [Matrix sealer](https://github.com/iokaio/munarium-matrix/blob/main/src/munarium-matrix-workers/src/evidence.rs) | The public citation label has row precision. For an assertion with one row reference, Server checks for a verbatim match in any cell of that row after trimming surrounding whitespace. Assertions have no column binding. For multi-row derivations, Server validates the row references only. Arithmetic verification is unavailable. The Server row reader pages canonical CSV by zero-based position in the sealed artifact, which is distinct from a keyed row ID. Parquet is replayed byte-for-byte and has no row decoding on that route. A truncated result covers only the retained rows. [Server citation and assertion checks](../src/munarium-server/src/verification.rs) · [Server row reader](../src/munarium-server/src/evidence_routes.rs) · [Matrix coverage rules](https://github.com/iokaio/munarium-matrix/blob/main/docs/architecture.md#seven-guarantees) |
| MCP | Server's `search_collection`, `ask_collections`, and session and evidence tools inherit the precision of their native results or bounded projections. A keyed recovery receipt carries outcome identifiers. Matrix's separate MCP profile exposes its sealed evidence ID and rows. [Server tool catalog and results](ops/mcp.md#tools) · [Server recovery receipts](ops/mcp.md#interrupted-calls-and-operation-keys-53) · [Matrix MCP implementation](https://github.com/iokaio/munarium-matrix/blob/main/src/munarium-matrix-server/src/mcp.rs) | A recovery receipt carries no cited text or new locator. Apply the document, session or sealed-row limits to the underlying result. |

## Interpret and resolve a document locator

- An existing `metadata.location` describes a zero-based half-open span in the
  index's **extracted text**. `utf8_start` and `utf8_length` count bytes.
  `character_start` and `character_length` count Unicode scalar values. Byte
  offsets into the original binary, Word page numbers and page geometry remain
  unknown. [Offset and block calculation](../src/munarium-retrieval-pg/src/provenance.rs)
- Only DOCX extraction and the feature-gated local `OcrExtractor` populate
  `numbers`. DOCX records one-based extracted paragraph numbers with
  `unit: "paragraph"`. Local OCR records one-based raster page numbers with
  `unit: "page"`. The list contains the blocks that overlap the chunk's span.
  [DOCX extractor](../src/munarium-extract/src/docx.rs) ·
  [Local OCR extractor](../src/munarium-extract/src/ocr.rs) ·
  [Extractor feature and registry](../src/munarium-extract/src/lib.rs)
- When a location is available for inline `PdfTextExtractor`,
  `IsolatedPdfExtractor`, Document Intelligence escalation, or plain or
  caller-extracted text, it carries offsets with `unit: "page"` and an empty
  `numbers` list. Page position is unknown for these paths.
  [Inline PDF extractor](../src/munarium-extract/src/pdf.rs) ·
  [Isolated PDF extractor](../src/munarium-extract/src/isolated/mod.rs) ·
  [Document Intelligence escalation](../src/munarium-retrieval-pg/src/lib.rs) ·
  [Plain text extraction](../src/munarium-extract/src/lib.rs)
- Preserve the index pin and its extraction identity when reproducing the text.
  `metadata.extraction_method` names the method, while the extractor registry
  identity participates in the index identity. The locator mapper uses ordered
  exact substring matches. If normalization prevents a match it leaves the
  location null and stops mapping later chunks. Older indexes may lack location
  metadata. A rebuild obtains the new index's provenance under its own identity.
  [Extractor identity](../src/munarium-extract/src/lib.rs) ·
  [Provenance mapping and tests](../src/munarium-retrieval-pg/src/provenance.rs) ·
  [Legacy file reference behavior](guides/collection-vocabularies.md#mapping-references-to-original-files)
- Resolve a document reference through the ingesting application's immutable
  file mapping. For a governed publication, use its parent collection and
  publication ID to recheck current Server authorization. The application also
  checks its own file permissions and compares the retained original's hash to
  the indexed hash. If the original is denied, absent or replaced, treat it as
  unavailable for that reference. [Original-file resolution](guides/collection-vocabularies.md#mapping-references-to-original-files)

- Workbook, sheet and cell or range identity are unknown for current document
  citations. A flattened CSV or a Matrix row materialized as document text
  supplies text for chunking. Use sealed Matrix results for structured row
  identity. [Extractor registry](../src/munarium-extract/src/lib.rs) ·
  [Matrix materialization](https://github.com/iokaio/munarium-matrix/blob/main/docs/architecture.md#three-modes)

## Decided v1.5 target

The 3 December 2026 decision sets format-specific precision for v1.5. The
locator fields and wire representation are still to be designed.
[Maintainer decision](design/implementation-ledger.md#maintainer-decisions-3-december-2026)

| Source format | Planned locator precision |
|---|---|
| DOCX and Markdown | Paragraph-number spans |
| Code | Line-number ranges |
| Tables, spreadsheets and CSV | Column/row pairs and ranges |
| PDF and other formats | Open |

The design still needs a locator version, numbering and range conventions,
a first spreadsheet format, OCR uncertainty rules and a decision on answer-span
validation.
Workbook locators need a pinned content hash and stable sheet identity, with
literal values, stored formulas and cached results represented distinctly.
Qualification needs coverage for normalization, separators, repeated passages
and missing locations. In v1.5, coverage reporting will flag incomplete
extraction and locator coverage. Verification can proceed with those gaps.
[Locator proposal](design/competitive-alignment.md#3-citations-preserve-exact-spans-and-cells) ·
[Exact-span indexing proposal](design/indexing-alignment.md#ix-3-p1--construct-chunks-with-exact-spans-and-verify-coverage) ·
[Maintainer decisions on locators and coverage](design/implementation-ledger.md#maintainer-decisions-3-december-2026)

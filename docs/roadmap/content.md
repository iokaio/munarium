<!-- SPDX-License-Identifier: Apache-2.0 -->
# 1.7 roadmap: Languages and content types

Global organizations need questions and answers across languages. After
ordinary documents, the most valuable content is in meetings, scanned
forms, tables inside PDFs and images. This page proposes support for
both.

Nothing on this page is decided.

## 1.6 today

- **Extraction.** Server extracts DOCX, PDF, spreadsheet and Markdown
  content locally. OCR is available through a feature-gated local
  extractor and through paid Azure Document Intelligence escalation
  ([document intelligence](../../server/docs/guides/document-intelligence.md)).
- **Citations.** Point to paragraphs, pages, and spreadsheet cells
  ([citation locators](../../server/docs/reference/citation-locators.md)).
- **Lens.** Serves pinned embedding and rerank models. The current
  families were chosen for English retrieval quality. Multilingual
  quality has not been measured.
- **Not supported.** Audio, video, meeting transcripts and image content
  are not ingested.

## C1 Multilingual retrieval and answers

**What.** Ask in one language and find evidence written in another, and
get the answer in the asker's language with citations to the original
text.

**Design.**
- **Lens.** Lens adds a multilingual embedding and rerank family through
  its [model catalog](architecture.md#3-the-model-family-is-wired-in).
- **Language detection.** Each document and chunk records its language.
  Collections can declare their languages.
- **Answers.** The answer is written in the asker's language. Quotations
  stay in the original language, with an optional translation marked as
  a translation.
- **Vocabularies.** Vocabularies can hold terms in several languages.
- **Evaluation.** Each supported language needs its own frozen evaluation
  cases before it is listed as supported.

**Size.** M for Lens, M for Server.

## C2 Meeting and call transcripts

**What.** Ingest meeting recordings and transcripts so decisions and
commitments made in meetings can be found and cited.

**Design.**
- **Inputs.** Transcripts from Microsoft Teams and other meeting tools
  where they can be exported, and audio through a speech-to-text step.
  Speech-to-text runs locally or through a configured endpoint, with the
  same opt-in rules as other paid processing.
- **Citations.** Point to a speaker and a time range.
- **Access.** Meeting attendees and source permissions decide who may see
  a transcript, through the [source permission](connectors.md#source-permissions-carried-into-server)
  model.
- **Personal data.** Recordings and transcripts often contain personal
  data. Ingestion is opt-in per meeting series or channel.

**Size.** M.

## C3 Tables and forms in documents

**What.** Extract tables from PDFs and scanned forms as structured
content, so answers can cite a cell and numbers can be checked.

**Design.**
- **Extraction.** Table extraction produces rows and columns, with a
  locator for each cell.
- **Numbers.** Extracted tables can be sealed as evidence and cited like
  Matrix results. They are marked as extracted, not as verified query
  results, because extraction can be wrong.
- **Forms.** Field-value extraction for repeated forms, with a confidence
  per field. Low-confidence fields are flagged.

**Size.** M.

## C4 Images and diagrams

**What.** Find and cite information in images and diagrams within
documents.

**Design.** An optional image description step, run locally or through a
configured endpoint, adds searchable text for each image. That text is
marked as generated. A citation points to the image and its page, never
only to the generated text.

**Size.** M.

## Work units

| Unit | What | Repositories | Size | Depends on |
|---|---|---|---|---|
| CT1 | Multilingual Lens model family (C1) | Lens | M | [Lens model catalog](architecture.md#3-the-model-family-is-wired-in) |
| CT2 | Language detection, multilingual answers and vocabularies (C1) | Server | M | CT1 |
| CT3 | Table and form extraction with cell citations (C3) | Server | M | None |
| CT4 | Transcript ingestion with speaker and time citations (C2) | Server, Matrix | M | [Source permissions](connectors.md#source-permissions-carried-into-server) |
| CT5 | Image description and citations (C4) | Server | M | None |

## Decisions needed

1. **First languages.** **Recommendation:** English plus four or five
   widely used business languages, chosen with early customers. Each
   needs evaluation cases before it is listed.
2. **Generated text for images and audio.** **Recommendation:** always
   marked as generated in the index and in citations, and never sealed as
   evidence on its own.

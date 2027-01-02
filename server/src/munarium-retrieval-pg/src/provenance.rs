// SPDX-License-Identifier: Apache-2.0
//! Locations describe the exact extracted text of a pinned index, not mutable files.
use crate::passages::{placed, Placed, PLACED_PAGE};
use crate::{chunk_text, storage_err, PgRetrieval, EXACT_CHUNKER_VERSION};
use munarium_core::{retrieval::SearchHit, KernelError, Result};
use munarium_extract::{
    CellSpan, Coordinates, Extracted, ExtractionMethod, Layout, LineRegion, Located, PageRegions,
    RegionMissing,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use sqlx::Row;
use std::collections::{BTreeMap, HashMap};
use std::ops::Range;

/// Only exact, ordered matches get offsets. Paragraph whitespace normalization
/// can make a packed chunk non-contiguous in the extracted text; never invent
/// a location in that case. UTF-8 bytes and Unicode scalar offsets are explicit.
pub fn locations(extracted: &Extracted, max_chars: usize) -> Vec<Value> {
    let mut cursor = 0;
    chunk_text(&extracted.text, max_chars)
        .iter()
        .map(|chunk| location(extracted, chunk, &mut cursor))
        .collect()
}

pub(crate) fn location(extracted: &Extracted, chunk: &str, cursor: &mut usize) -> Value {
    let found = extracted.text[*cursor..].find(chunk).map(|n| *cursor + n);
    // After an unmatched normalized chunk, later repeated text could refer
    // to that earlier chunk. Stop mapping rather than guess its position.
    if found.is_none() {
        *cursor = extracted.text.len();
    }
    let location = found.map(|start| {
        let end = start + chunk.len();
        *cursor = end;
        let blocks: Vec<usize> = extracted.pages.iter().filter(|p| p.start < end && p.end > start).map(|p| p.number).collect();
        json!({"utf8_start": start, "utf8_length": chunk.len(),
            "character_start": extracted.text[..start].chars().count(), "character_length": chunk.chars().count(),
            "unit": if extracted.method == ExtractionMethod::Docx { "paragraph" } else { "page" },
            "numbers": blocks})
    });
    json!({"location": location, "extraction_method": extracted.method.as_str()})
}

#[derive(Debug, Clone, Default)]
pub(crate) struct SpanAudit {
    digest: Sha256,
    pub(crate) chunks: i64,
    located: i64,
}

impl SpanAudit {
    pub(crate) fn add(&mut self, chunk: &str, metadata: &Value) {
        let mut canonical = metadata.clone();
        canonical.sort_all_objects();
        self.digest.update(Sha256::digest(chunk.as_bytes()));
        self.digest
            .update(Sha256::digest(canonical.to_string().as_bytes()));
        self.chunks += 1;
        if metadata["location"]["unit"].is_string() {
            self.located += 1;
        }
    }

    fn hash(&self) -> Vec<u8> {
        self.digest.clone().finalize().to_vec()
    }
}

#[derive(Debug, Clone)]
pub(crate) struct SourceOutcome {
    status: &'static str,
    method: &'static str,
    text_hash: Vec<u8>,
    partial: bool,
    gap: Option<&'static str>,
    audit: SpanAudit,
}

impl SourceOutcome {
    pub(crate) fn matches(&self, audit: &SpanAudit) -> bool {
        self.audit.chunks == audit.chunks && self.audit.hash() == audit.hash()
    }
}

enum Block<'a> {
    Unknown,
    Paragraph(usize),
    Line { first: usize, last: usize },
    Page(usize),
    Cell(&'a CellSpan),
}

fn exact_slice(text: &str, span: Range<usize>, chunk: &str) -> Result<()> {
    if !chunk.is_empty() && text.get(span) == Some(chunk) {
        return Ok(());
    }
    Err(KernelError::Storage(
        "chunk span does not match the extracted text".into(),
    ))
}

fn validate_blocks(source: &Located) -> Result<()> {
    let mut previous_end = 0;
    let mut previous_number = 0;
    let mut validate = |start: usize, end: usize, valid_coordinate: bool| {
        if !valid_coordinate
            || start < previous_end
            || source.extracted.text.get(start..end).is_none()
        {
            return Err(KernelError::Storage(
                "extractor returned an invalid or overlapping block span".into(),
            ));
        }
        previous_end = end;
        Ok(())
    };
    match &source.coordinates {
        Coordinates::Page | Coordinates::Paragraph => {
            for page in &source.extracted.pages {
                validate(page.start, page.end, page.number > previous_number)?;
                previous_number = page.number;
            }
        }
        Coordinates::Cells(cells) => {
            for cell in cells {
                validate(
                    cell.start,
                    cell.end,
                    cell.start < cell.end
                        && cell.row > 0
                        && cell.column > 0
                        && !cell.sheet.is_empty(),
                )?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn cell_address(mut column: u32, row: u32) -> String {
    let mut letters = Vec::new();
    while column > 0 {
        column -= 1;
        letters.push(char::from(b'A' + (column % 26) as u8));
        column /= 26;
    }
    let mut cell: String = letters.into_iter().rev().collect();
    cell.push_str(&row.to_string());
    cell
}

/// More rectangles than this do not help a reader to find a passage. A passage
/// that touches more lines gets none, with the reason `too_many_lines`.
const MAX_CITATION_LINES: usize = 200;

/// Record the rectangles of the lines that a chunk touches, or the reason why
/// there are none. Where the chunk begins or ends inside a line, the rectangle
/// holds only the whole words of the chunk. `region_missing` beside `lines`
/// says why one rectangle around all of them could enclose other text, or that
/// a line of the chunk is not among them.
fn record_regions(
    page: &mut Value,
    text: &str,
    regions: &PageRegions,
    block: &Range<usize>,
    chunk: Range<usize>,
) {
    let (lines, reason) = chunk_lines(text, regions, block, &chunk);
    if !lines.is_empty() {
        page["lines"] = lines_record(&lines).into();
    }
    if let Some(reason) = reason {
        page["region_missing"] = reason.into();
    }
}

fn chunk_lines(
    text: &str,
    regions: &PageRegions,
    block: &Range<usize>,
    chunk: &Range<usize>,
) -> (Vec<LineRegion>, Option<&'static str>) {
    fn within<T>(
        items: &[T],
        span: impl Fn(&T) -> (u32, u32),
        range: &Range<usize>,
    ) -> Range<usize> {
        let first = items.partition_point(|item| span(item).1 as usize <= range.start);
        let last = items.partition_point(|item| (span(item).0 as usize) < range.end);
        first..last.max(first)
    }
    let line_span = |line: &LineRegion| (line.start, line.end);
    let gap_span = |gap: &munarium_extract::RegionGap| (gap.start, gap.end);
    let own_gaps = within(&regions.gaps, gap_span, chunk);
    if let Some(gap) = regions
        .gaps
        .get(own_gaps.start)
        .filter(|_| !own_gaps.is_empty())
    {
        return (Vec::new(), Some(gap.reason.as_str()));
    }
    let own = within(&regions.lines, line_span, chunk);
    let touched = &regions.lines[own.clone()];
    // Every letter of the chunk has to lie in one of the lines.
    let mut seen = chunk.start;
    let mut complete = !touched.is_empty();
    for line in touched {
        let before = text.get(seen..(line.start as usize).max(seen));
        complete &= before.is_some_and(|between| between.trim().is_empty());
        seen = line.end as usize;
    }
    complete &= seen >= chunk.end
        || text
            .get(seen..chunk.end)
            .is_some_and(|t| t.trim().is_empty());
    if !complete {
        return (Vec::new(), Some(RegionMissing::NotMeasured.as_str()));
    }
    if touched.len() > MAX_CITATION_LINES {
        return (Vec::new(), Some(RegionMissing::TooManyLines.as_str()));
    }
    let lines: Vec<LineRegion> = own
        .clone()
        .filter_map(|index| regions.part(index, text, chunk))
        .collect();
    if lines.len() < touched.len() {
        return (lines, Some("part_of_line"));
    }
    // Text of this page without a known place could lie between the lines.
    // Text outside the page does not, because every rectangle ends at its edge.
    let unplaced = regions.gaps[within(&regions.gaps, gap_span, block)]
        .iter()
        .any(|gap| gap.reason != RegionMissing::TextOutsidePage);
    if unplaced {
        return (lines, Some("other_text_unplaced"));
    }
    let on_page = within(&regions.lines, line_span, block);
    let around = lines.iter().skip(1).fold(lines[0], |a, b| LineRegion {
        left: a.left.min(b.left),
        top: a.top.min(b.top),
        right: a.right.max(b.right),
        bottom: a.bottom.max(b.bottom),
        ..a
    });
    // The rectangles of neighboring lines overlap a little in tight text.
    // Allow a quarter of the lower one of the two lines.
    let height = |line: &LineRegion| line.bottom - line.top;
    let lowest = lines.iter().map(height).min().unwrap_or(0);
    let inside = |line: &LineRegion| {
        let shared = line
            .bottom
            .min(around.bottom)
            .saturating_sub(line.top.max(around.top));
        shared.saturating_mul(4) > height(line).min(lowest)
            && line.left < around.right
            && line.right > around.left
    };
    // The words of a cut line that the chunk does not contain.
    let rest = touched.iter().zip(&lines).flat_map(|(line, part)| {
        let before = LineRegion {
            right: part.left,
            ..*line
        };
        let after = LineRegion {
            left: part.right,
            ..*line
        };
        [before, after]
    });
    let enclosed = regions.lines[on_page.start..own.start]
        .iter()
        .chain(&regions.lines[own.end..on_page.end.max(own.end)])
        .copied()
        .chain(rest.filter(|rest| rest.left < rest.right))
        .any(|line| inside(&line));
    (lines, enclosed.then_some("other_text_inside"))
}

/// `x y width height` of each line in points, separated by semicolons. As a
/// JSON array of numbers the same values take three times the space.
fn lines_record(lines: &[LineRegion]) -> String {
    let mut out = String::with_capacity(lines.len() * 22);
    for line in lines {
        if !out.is_empty() {
            out.push(';');
        }
        let values = [
            line.left,
            line.top,
            line.right - line.left,
            line.bottom - line.top,
        ];
        for (index, tenths) in values.into_iter().enumerate() {
            if index > 0 {
                out.push(' ');
            }
            out.push_str(&(tenths / 10).to_string());
            if tenths % 10 > 0 {
                out.push('.');
                out.push_str(&(tenths % 10).to_string());
            }
        }
    }
    out
}

/// The page of a Word passage when the file was last saved.
fn record_saved_page(location: &mut Value, layout: &Layout, chunk: Range<usize>) {
    let missing = match layout {
        Layout::LastSaved(breaks) => {
            let before = breaks.partition_point(|at| *at as usize <= chunk.start);
            if breaks
                .get(before)
                .is_none_or(|at| *at as usize >= chunk.end)
            {
                location["page"] = json!({ "number": before + 1, "basis": "last_saved_layout" });
                return;
            }
            "several_pages"
        }
        Layout::NoPages(reason) => reason.as_str(),
        _ => return,
    };
    location["page_missing"] = missing.into();
}

/// Visit text and metadata together. Exact chunks are contiguous slices of a
/// parser block. The byte limit can be exceeded only by a single UTF-8 scalar.
pub(crate) fn visit_index_chunks(
    source: &Located,
    exact: bool,
    max_chars: usize,
    mut visit: impl FnMut(String, Value) -> Result<()>,
) -> Result<Option<SourceOutcome>> {
    let extracted = &source.extracted;
    let text = &extracted.text;
    if !exact {
        let mut cursor = 0;
        crate::direct::visit_chunks(text, max_chars, |chunk| {
            let metadata = location(extracted, &chunk, &mut cursor);
            visit(chunk, metadata)
        })?;
        return Ok(None);
    }
    validate_blocks(source)?;

    let mut cursor = 0;
    let mut scalar = 0;
    let mut audit = SpanAudit::default();
    let mut partial = source.partial;
    let mut block = |range: Range<usize>, block: Block<'_>| -> Result<()> {
        let value = text.get(range.clone()).ok_or_else(|| {
            KernelError::Storage("extractor returned an invalid block span".into())
        })?;
        if range.start < cursor {
            return Err(KernelError::Storage(
                "extractor returned overlapping block spans".into(),
            ));
        }
        partial |= !text[cursor..range.start].trim().is_empty();
        scalar += text[cursor..range.start].chars().count();
        cursor = range.start;
        if value.trim().is_empty() {
            scalar += value.chars().count();
            cursor = range.end;
            return Ok(());
        }

        let (unit, numbers) = match block {
            Block::Paragraph(n) => (Some("paragraph"), vec![n]),
            Block::Line { first, last } if first == last => (Some("line"), vec![first]),
            Block::Line { first, last } => (Some("line"), vec![first, last]),
            Block::Page(n) => (Some("page"), vec![n]),
            Block::Cell(_) => (Some("cell"), Vec::new()),
            Block::Unknown => (None, Vec::new()),
        };
        let mut page_scalar = 0;
        while cursor < range.end {
            let rest = &text[cursor..range.end];
            let len = rest
                .floor_char_boundary(max_chars)
                .max(rest.ceil_char_boundary(1));
            let chunk = &rest[..len];
            exact_slice(text, cursor..cursor + len, chunk)?;
            let character_length = chunk.chars().count();
            let mut location = json!({
                "profile": EXACT_CHUNKER_VERSION, "unit": unit, "numbers": numbers,
                "utf8_start": cursor, "utf8_length": len,
                "character_start": scalar, "character_length": character_length,
            });
            match &block {
                Block::Line { first, last } => {
                    location["line"] = json!({ "start": first, "end": last });
                }
                Block::Page(n) => {
                    location["page"] = json!({
                        "number": n, "utf8_start": cursor - range.start, "utf8_length": len,
                        "character_start": page_scalar, "character_length": character_length,
                    });
                    let chunk = cursor..cursor + len;
                    match &extracted.layout {
                        Layout::Measured(regions) => {
                            record_regions(&mut location["page"], text, regions, &range, chunk);
                        }
                        _ => {
                            location["page"]["region_missing"] =
                                RegionMissing::NotMeasured.as_str().into();
                        }
                    }
                }
                Block::Paragraph(_) => {
                    record_saved_page(&mut location, &extracted.layout, cursor..cursor + len);
                }
                Block::Cell(cell) => {
                    location["cell"] = json!({
                        "sheet": cell.sheet.as_ref(), "row": cell.row, "column": cell.column,
                        "address": cell_address(cell.column, cell.row),
                        "value_kind": cell.value_kind.as_str(),
                    });
                }
                _ => {}
            }
            let metadata =
                json!({ "location": location, "extraction_method": extracted.method.as_str() });
            audit.add(chunk, &metadata);
            visit(chunk.to_owned(), metadata)?;
            cursor += len;
            scalar += character_length;
            page_scalar += character_length;
        }
        Ok(())
    };
    match &source.coordinates {
        Coordinates::Unknown => block(0..text.len(), Block::Unknown)?,
        Coordinates::Paragraph | Coordinates::Page => {
            for span in &extracted.pages {
                let coordinate = match &source.coordinates {
                    Coordinates::Paragraph => Block::Paragraph(span.number),
                    _ => Block::Page(span.number),
                };
                block(span.start..span.end, coordinate)?;
            }
        }
        Coordinates::Line => {
            let mut start = 0;
            let mut pending: Option<(Range<usize>, usize, usize)> = None;
            for (index, line) in text.split_inclusive('\n').enumerate() {
                let content = line.trim_end_matches(['\r', '\n']);
                let end = start + content.len();
                let number = index + 1;
                if !content.trim().is_empty() {
                    match &mut pending {
                        Some((range, _, last)) if end - range.start <= max_chars => {
                            range.end = end;
                            *last = number;
                        }
                        _ => {
                            if let Some((range, first, last)) = pending.take() {
                                block(range, Block::Line { first, last })?;
                            }
                            pending = Some((start..end, number, number));
                        }
                    }
                }
                start += line.len();
            }
            if let Some((range, first, last)) = pending {
                block(range, Block::Line { first, last })?;
            }
        }
        Coordinates::Cells(cells) => {
            for cell in cells {
                block(cell.start..cell.end, Block::Cell(cell))?;
            }
        }
    }
    partial |= !text[cursor..].trim().is_empty();
    Ok(Some(SourceOutcome {
        status: extracted.status_label(),
        method: extracted.method.as_str(),
        text_hash: Sha256::digest(text.as_bytes()).to_vec(),
        partial,
        gap: source.gap,
        audit,
    }))
}

pub(crate) struct PreparedChunks {
    pub(crate) texts: Vec<String>,
    pub(crate) metadata: Vec<Value>,
    pub(crate) outcome: Option<SourceOutcome>,
}

impl PgRetrieval {
    pub(crate) fn prepare_index_chunks(
        &self,
        source: &Located,
        max_chars: usize,
    ) -> Result<PreparedChunks> {
        let mut texts = Vec::new();
        let mut metadata = Vec::new();
        let outcome = visit_index_chunks(
            source,
            self.exact_max_chars.is_some(),
            max_chars,
            |text, location| {
                texts.push(text);
                metadata.push(location);
                Ok(())
            },
        )?;
        Ok(PreparedChunks {
            texts,
            metadata,
            outcome,
        })
    }

    pub(crate) async fn record_source_outcome(
        &self,
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        index: &str,
        source: &str,
        hash: &str,
        path: &str,
        outcome: &SourceOutcome,
    ) -> Result<()> {
        sqlx::query(
            "INSERT INTO index_source_outcomes
               (tenant_id, index_version_id, source_id, source_hash, source_path,
                extraction_status, extraction_method, extracted_text_sha256, partial,
                chunk_count, located_count, span_sha256, extraction_gap)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13)",
        )
        .bind(&self.tenant_id)
        .bind(index)
        .bind(source)
        .bind(hash)
        .bind(path)
        .bind(outcome.status)
        .bind(outcome.method)
        .bind(&outcome.text_hash)
        .bind(outcome.partial)
        .bind(outcome.audit.chunks)
        .bind(outcome.audit.located)
        .bind(outcome.audit.hash())
        .bind(outcome.gap)
        .execute(&mut **tx)
        .await
        .map_err(storage_err)?;
        Ok(())
    }

    /// Compare the stored chunks with the receipts computed from their exact
    /// source slices, without reopening originals or repeating OCR.
    pub async fn index_location_coverage(&self, index: &str) -> Result<Value> {
        let (_, coverage) = self.coverage_with_collection(index).await?;
        Ok(coverage)
    }

    // Verification needs the authorized version's partition key even when
    // this version predates location receipts.
    pub(crate) async fn coverage_with_collection(
        &self,
        index: &str,
    ) -> Result<(Option<String>, Value)> {
        let row = sqlx::query("SELECT collection_id, shape_ref, manifest FROM index_versions WHERE tenant_id=$1 AND id=$2")
            .bind(&self.tenant_id).bind(index).fetch_optional(self.pool()).await.map_err(storage_err)?
            .ok_or_else(|| KernelError::NotFound { kind: "index", id: index.to_string() })?;
        let collection: Option<String> = row.get("collection_id");
        let shape: String = row.get("shape_ref");
        if let Some(id) = &collection {
            self.assert_collection_version_readable(id, index).await?;
        } else {
            self.assert_scope_readable("shape", &shape).await?;
        }
        let manifest: Value = row.get("manifest");
        let Some(intended) = manifest["location_coverage_sources"].as_u64() else {
            return Ok((collection, json!({ "status": "granularity unavailable" })));
        };
        let outcomes = sqlx::query(
            "SELECT source_id, source_hash, source_path, extraction_status, partial,
                    chunk_count, located_count, span_sha256, extraction_gap
               FROM index_source_outcomes WHERE tenant_id=$1 AND index_version_id=$2",
        )
        .bind(&self.tenant_id)
        .bind(index)
        .fetch_all(self.pool())
        .await
        .map_err(storage_err)?;
        let source_ids: Vec<_> = outcomes
            .iter()
            .map(|r| r.get::<String, _>("source_id"))
            .collect();
        self.assert_sources_readable(&source_ids).await?;

        // The documents of a version in parts carry the numbers that its build
        // counted from the same passages.
        let counted = match self.in_parts(index).await? {
            true => Some(self.counted_documents(index).await?),
            false => None,
        };
        let mut extraction_gaps = 0;
        let mut extraction_gap_reasons = BTreeMap::new();
        let mut invalid_sources = 0;
        let mut chunks = 0i64;
        let mut located = 0i64;
        for row in &outcomes {
            let source: &str = row.get("source_id");
            let hash: &str = row.get("source_hash");
            let path: &str = row.get("source_path");
            let expected_span_hash: Vec<u8> = row.get("span_sha256");
            let mut audit = SpanAudit::default();
            let mut valid = true;
            let mut after = -1i32;
            while counted.is_none() {
                let page = match &collection {
                    Some(collection) => {
                        self.passages(collection, index)
                            .of_document(source, after)
                            .await?
                    }
                    None => self.legacy_of_document(index, source, after).await?,
                };
                for chunk in &page {
                    valid &= i64::from(chunk.ordinal) == audit.chunks
                        && chunk.chunk_id == format!("{source}#{}", chunk.ordinal)
                        && chunk.source_hash == hash
                        && chunk.source_path.as_deref() == Some(path);
                    audit.add(&chunk.text, &chunk.metadata);
                    after = chunk.ordinal;
                }
                if page.len() < PLACED_PAGE {
                    break;
                }
            }
            if let Some(counted) = &counted {
                audit.chunks = row.get("chunk_count");
                valid = counted.get(source).is_some_and(|d| {
                    (d.source_hash.as_str(), d.source_path.as_str(), d.passages)
                        == (hash, path, Some(audit.chunks))
                });
            } else {
                valid &= audit.chunks == row.get::<i64, _>("chunk_count")
                    && audit.hash() == expected_span_hash;
            }
            invalid_sources += u64::from(!valid);
            extraction_gaps += u64::from(
                row.get::<&str, _>("extraction_status") != "ok" || row.get::<bool, _>("partial"),
            );
            if let Some(reason) = row.get::<Option<&str>, _>("extraction_gap") {
                *extraction_gap_reasons.entry(reason).or_insert(0u64) += 1;
            }
            chunks += audit.chunks;
            if valid {
                located += row.get::<i64, _>("located_count");
            }
        }
        let total: i64 = match &collection {
            Some(collection) => self.passages(collection, index).count().await?,
            None => sqlx::query_scalar(
                "SELECT count(*) FROM index_chunks WHERE tenant_id = $1 AND index_version_id = $2",
            )
            .bind(&self.tenant_id)
            .bind(index)
            .fetch_one(self.pool())
            .await
            .map_err(storage_err)?,
        };
        let missing_outcomes = intended.saturating_sub(outcomes.len() as u64);
        let complete = intended == outcomes.len() as u64
            && extraction_gaps == 0
            && invalid_sources == 0
            && total == chunks
            && total == located;
        Ok((
            collection,
            json!({
                "status": if complete { "complete" } else { "incomplete" },
                "intended_sources": intended, "source_outcomes": outcomes.len(),
                "missing_outcomes": missing_outcomes, "extraction_gaps": extraction_gaps,
                "extraction_gap_reasons": extraction_gap_reasons,
                "invalid_sources": invalid_sources, "chunks": total, "located_chunks": located,
                "chunks_without_outcome": total.saturating_sub(chunks).max(0),
            }),
        ))
    }

    async fn legacy_of_document(
        &self,
        index: &str,
        source: &str,
        after: i32,
    ) -> Result<Vec<Placed>> {
        let rows = sqlx::query(
            "SELECT c.chunk_id, c.ordinal, c.source_hash, c.text, p.source_path, p.metadata
               FROM index_chunks c
               LEFT JOIN chunk_provenance p USING (tenant_id, index_version_id, chunk_id)
              WHERE c.tenant_id = $1 AND c.index_version_id = $2 AND c.source_id = $3
                AND c.ordinal > $4
              ORDER BY c.ordinal LIMIT $5",
        )
        .bind(&self.tenant_id)
        .bind(index)
        .bind(source)
        .bind(after)
        .bind(PLACED_PAGE as i64)
        .fetch_all(self.pool())
        .await
        .map_err(storage_err)?;
        Ok(rows.into_iter().map(placed).collect())
    }

    pub(crate) async fn record_chunk_provenance(
        &self,
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        index: &str,
        source: &str,
        path: &str,
        rows: Vec<Value>,
    ) -> Result<()> {
        if rows.is_empty() {
            return Ok(());
        }
        sqlx::query("INSERT INTO chunk_provenance (tenant_id, index_version_id, chunk_id, source_path, metadata)
            SELECT $1, $2, $3 || '#' || (r.ordinal - 1)::text, $4, r.metadata
              FROM jsonb_array_elements($5) WITH ORDINALITY AS r(metadata, ordinal)
            ON CONFLICT DO NOTHING")
            .bind(&self.tenant_id).bind(index).bind(source).bind(path).bind(json!(rows)).execute(&mut **tx).await.map_err(storage_err)?;
        Ok(())
    }

    pub async fn enrich_chunk_provenance(&self, index: &str, hits: &mut [SearchHit]) -> Result<()> {
        let ids: Vec<&str> = hits.iter().map(|h| h.chunk_id.as_str()).collect();
        let sources: Vec<&str> = hits.iter().map(|h| h.source_id.as_str()).collect();
        let rows = sqlx::query(
            "SELECT p.chunk_id, p.source_path, p.metadata
               FROM unnest($3::text[], $4::text[]) AS h(chunk_id, source_id)
               JOIN chunk_provenance p
                 ON p.tenant_id = $1 AND p.chunk_id = h.chunk_id
                AND p.index_version_id = ANY(ARRAY[$2, (SELECT passage_base($1, $2))])
              WHERE p.index_version_id = $2 OR NOT EXISTS (
                    SELECT FROM index_version_replaced r
                     WHERE r.tenant_id = $1 AND r.index_version_id = $2 AND r.source_id = h.source_id)",
        )
        .bind(&self.tenant_id)
        .bind(index)
        .bind(ids)
        .bind(sources)
        .fetch_all(&mut *self.reader().await?)
        .await
        .map_err(storage_err)?;
        let by_id: HashMap<String, (String, Value)> = rows
            .iter()
            .map(|r| (r.get("chunk_id"), (r.get("source_path"), r.get("metadata"))))
            .collect();
        for hit in hits {
            if hit
                .chunk_id
                .rsplit_once('#')
                .is_none_or(|(source, _)| source != hit.source_id)
            {
                continue;
            }
            if let Some((path, metadata)) = by_id.get(&hit.chunk_id) {
                hit.source_path = path.clone();
                hit.metadata = Some(metadata.clone());
            }
        }
        Ok(())
    }

    /// Compatibility for artifacts built before source hashes were recorded.
    /// Read ONLY the pinned chunk rows; never substitute current source hashes.
    pub async fn pinned_source_hashes(
        &self,
        index: &str,
        collection: Option<&str>,
        ids: &[String],
    ) -> Result<HashMap<String, String>> {
        let rows: Vec<(String, String)> = if let Some(collection) = collection {
            self.passages(collection, index).source_hashes(ids).await?
        } else {
            sqlx::query_as("SELECT DISTINCT source_id, source_hash FROM index_chunks WHERE tenant_id=$1 AND index_version_id=$2 AND source_id=ANY($3)")
                .bind(&self.tenant_id).bind(index).bind(ids).fetch_all(&mut *self.reader().await?).await.map_err(storage_err)?
        };
        let mut hashes = HashMap::new();
        for (id, hash) in rows {
            if hashes
                .insert(id, hash.clone())
                .is_some_and(|old| old != hash)
            {
                return Err(munarium_core::KernelError::Storage(
                    "pinned index has conflicting source hashes".into(),
                ));
            }
        }
        Ok(hashes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use munarium_extract::{ExtractionStatus, PageSpan};

    #[test]
    fn offline_legacy_chunks_and_recipes_match_wave_one() {
        const FIXTURES: &str =
            include_str!("../../munarium-retrieval/tests/fixtures/legacy-inputs.json");
        let fixtures: Value = serde_json::from_str(FIXTURES).unwrap();
        let expected: Value = serde_json::from_str(include_str!(
            "../../munarium-retrieval/tests/fixtures/legacy-offline.json"
        ))
        .unwrap();
        let versions: Value = serde_json::from_str(include_str!(
            "../../munarium-retrieval/tests/fixtures/legacy-db.json"
        ))
        .unwrap();
        let default = munarium_shapes::parse_shape(
            "apiVersion: munarium.ioka.io/v1\nkind: Shape\nmetadata: {name: legacy-golden, version: 1}\nspec:\n  chunking: {}\n"
        ).unwrap();
        let chunking = default.doc.spec.chunking.unwrap();
        assert_eq!(
            (chunking.strategy.as_str(), chunking.max_chars),
            ("para@1", 2000)
        );
        let registry = munarium_extract::ExtractorRegistry::new();
        let mut actual = Vec::new();
        let mut source_set = Vec::new();
        for source in fixtures.as_array().unwrap() {
            let bytes = hex::decode(source["hex"].as_str().unwrap()).unwrap();
            let media = source["media"].as_str().unwrap();
            let path = source["path"].as_str().unwrap();
            let extracted = registry.extract(media, &bytes);
            let limit = source["limit"].as_u64().unwrap() as usize;
            let mut chunks = Vec::new();
            let mut locations = Vec::new();
            visit_index_chunks(
                &Located::unknown(extracted),
                false,
                limit,
                |chunk, metadata| {
                    chunks.push(chunk);
                    locations.push(metadata);
                    Ok(())
                },
            )
            .unwrap();
            actual.push(json!([path, chunks, locations]));
            let id = munarium_core::sources::source_id("ix3-legacy-golden-v1", path);
            source_set.push(format!("{id}:{}", hex::encode(Sha256::digest(&bytes))));
        }
        assert_eq!(json!(actual), expected);
        source_set.sort();
        let recipe = format!(
            "legacy-golden@1|{}|{}|{}|{}",
            crate::CHUNKER_VERSION,
            crate::LOCAL_EMBEDDER,
            registry.version(),
            source_set.join(",")
        );
        assert_eq!(crate::recipe_version_id(&recipe), versions["shape"]["id"]);
        assert_eq!(
            crate::recipe_version_id(&format!("col-00000000000000000000000000000031|{recipe}")),
            versions["collection"]["id"]
        );
    }

    #[test]
    fn the_chunk_visitor_rejects_invalid_page_and_cell_blocks_before_emitting() {
        for (start, end, overlap) in [(0, 999, false), (1, 3, false), (3, 2, false), (2, 4, true)] {
            for cell in [false, true] {
                let mut source = Located::unknown(Extracted {
                    text: "écho".into(),
                    status: ExtractionStatus::Ok,
                    method: ExtractionMethod::PdfTextLayer,
                    pages: Vec::new(),
                    layout: munarium_extract::Layout::None,
                    note: None,
                    failure: None,
                });
                if cell {
                    let make = |start, end, column| CellSpan {
                        start,
                        end,
                        row: 1,
                        column,
                        sheet: "Harbor".into(),
                        value_kind: munarium_extract::CellValueKind::Literal,
                    };
                    let mut cells = Vec::new();
                    if overlap {
                        cells.push(make(0, 3, 1));
                    }
                    cells.push(make(start, end, 2));
                    source.coordinates = Coordinates::Cells(cells);
                } else {
                    if overlap {
                        source.extracted.pages.push(PageSpan {
                            number: 1,
                            start: 0,
                            end: 3,
                        });
                    }
                    source.extracted.pages.push(PageSpan {
                        number: 2,
                        start,
                        end,
                    });
                    source.coordinates = Coordinates::Page;
                }
                let mut calls = 0;
                assert!(visit_index_chunks(&source, true, 16, |_, _| {
                    calls += 1;
                    Ok(())
                })
                .is_err());
                assert_eq!(calls, 0);
            }
        }
        let mut forged = Located::unknown(Extracted {
            text: "Harbor".into(),
            status: ExtractionStatus::Ok,
            method: ExtractionMethod::PdfTextLayer,
            pages: vec![PageSpan {
                number: 0,
                start: 0,
                end: 6,
            }],
            layout: munarium_extract::Layout::None,
            note: None,
            failure: None,
        });
        forged.coordinates = Coordinates::Page;
        assert!(
            visit_index_chunks(&forged, true, 16, |_, _| panic!("forged PDF page emitted"))
                .is_err()
        );
        forged.coordinates = Coordinates::Cells(vec![CellSpan {
            start: 0,
            end: 6,
            row: 0,
            column: 1,
            sheet: "Harbor".into(),
            value_kind: munarium_extract::CellValueKind::Literal,
        }]);
        assert!(
            visit_index_chunks(&forged, true, 16, |_, _| panic!("forged cell emitted")).is_err()
        );
    }
    #[test]
    fn unicode_and_repeated_passages_get_ordered_locations_and_docx_is_not_a_page() {
        let extracted = Extracted {
            text: "écho\n\nécho".into(),
            method: ExtractionMethod::Docx,
            status: ExtractionStatus::Ok,
            pages: vec![
                PageSpan {
                    number: 1,
                    start: 0,
                    end: 5,
                },
                PageSpan {
                    number: 2,
                    start: 7,
                    end: 12,
                },
            ],
            layout: munarium_extract::Layout::None,
            note: None,
            failure: None,
        };
        let mapped = locations(&extracted, 5);
        assert_eq!(mapped[0]["location"]["character_length"], 4);
        assert_eq!(mapped[1]["location"]["utf8_start"], 7);
        assert_eq!(mapped[1]["location"]["character_start"], 6);
        assert_eq!(mapped[1]["location"]["unit"], "paragraph");
        assert_eq!(mapped[1]["location"]["numbers"], json!([2]));
    }
    #[test]
    fn normalized_packing_does_not_invent_offsets() {
        let extracted = Extracted {
            text: "First  \n\n  Second".into(),
            method: ExtractionMethod::Text,
            status: ExtractionStatus::Ok,
            pages: vec![],
            layout: munarium_extract::Layout::None,
            note: None,
            failure: None,
        };
        assert!(locations(&extracted, 100)[0]["location"].is_null());
    }

    fn exact_chunks(media: &str, text: &str, max_chars: usize) -> Vec<(String, Value)> {
        let source = munarium_extract::ExtractorRegistry::new().extract_located(
            media,
            "fixture",
            text.as_bytes(),
            &Default::default(),
        );
        let mut chunks = Vec::new();
        visit_index_chunks(&source, true, max_chars, |text, metadata| {
            chunks.push((text, metadata["location"].clone()));
            Ok(())
        })
        .unwrap();
        chunks
    }

    #[test]
    fn exact_spans_keep_unicode_and_repeated_occurrences_distinct() {
        let text = "é🐈\r\n  \r\né🐈";
        let chunks = exact_chunks("text/markdown", text, 10);
        assert_eq!(chunks.len(), 2);
        assert_eq!(chunks[0].0, chunks[1].0);
        assert_eq!(chunks[0].1["utf8_length"], 6);
        assert_eq!(chunks[0].1["character_length"], 2);
        assert_eq!(chunks[1].1["utf8_start"], 12);
        assert_eq!(chunks[1].1["character_start"], 8);
        assert_eq!(chunks[1].1["numbers"], json!([2]));
    }

    /// A page of text whose lines have the given corners, in tenths.
    fn page_of(text: &str, lines: &[(&str, [u32; 4])]) -> Located {
        let mut regions = PageRegions::default();
        let mut from = 0;
        for (words, [left, top, right, bottom]) in lines {
            let start = from + text[from..].find(words).unwrap();
            from = start + words.len();
            regions.lines.push(LineRegion {
                start: start as u32,
                end: from as u32,
                left: *left,
                top: *top,
                right: *right,
                bottom: *bottom,
                first_cut: 0,
            });
        }
        let mut source = Located::unknown(Extracted {
            text: text.into(),
            status: ExtractionStatus::Ok,
            method: ExtractionMethod::PdfTextLayer,
            pages: vec![PageSpan {
                number: 1,
                start: 0,
                end: text.len(),
            }],
            layout: Layout::Measured(Box::new(regions)),
            note: None,
            failure: None,
        });
        source.coordinates = Coordinates::Page;
        source
    }

    fn page_records(source: &Located, max_chars: usize) -> Vec<(String, Value)> {
        let mut out = Vec::new();
        visit_index_chunks(source, true, max_chars, |text, metadata| {
            out.push((text, metadata["location"]["page"].clone()));
            Ok(())
        })
        .unwrap();
        out
    }

    #[test]
    fn a_passage_records_the_lines_it_touches() {
        let text = "one line\n\ntwo lines\n\nthree";
        let source = page_of(
            text,
            &[
                ("one line", [720, 645, 1105, 756]),
                ("two lines", [720, 800, 1200, 911]),
                ("three", [720, 1000, 980, 1111]),
            ],
        );
        let all = page_records(&source, 100);
        assert_eq!(all.len(), 1);
        assert_eq!(
            all[0].1["lines"],
            "72 64.5 38.5 11.1;72 80 48 11.1;72 100 26 11.1"
        );
        assert!(all[0].1.get("region_missing").is_none());
        let each = page_records(&source, 10);
        assert_eq!(each.len(), 3);
        assert_eq!(each[1].0, "two lines\n");
        assert_eq!(each[1].1["lines"], "72 80 48 11.1");
    }

    #[test]
    fn a_passage_that_cuts_a_line_keeps_to_its_own_words() {
        let text = "one two three\n\nfour five";
        let mut source = page_of(
            text,
            &[
                ("one two three", [100, 100, 800, 200]),
                ("four five", [100, 300, 600, 400]),
            ],
        );
        let Layout::Measured(regions) = &mut source.extracted.layout else {
            unreachable!()
        };
        regions.cuts = vec![200, 400, 250];
        regions.lines[1].first_cut = 2;
        // "one tw", "o thre", "e\n\nfou" and "r five".
        let chunks = page_records(&source, 6);
        assert_eq!(chunks[0].1["lines"], "10 10 20 10");
        assert_eq!(chunks[1].1["region_missing"], "part_of_line");
        assert!(chunks[1].1.get("lines").is_none());
        assert_eq!(chunks[2].1["region_missing"], "part_of_line");
        assert_eq!(chunks[3].1["lines"], "35 30 25 10");
        assert!(chunks[3].1.get("region_missing").is_none());
        // One rectangle around "two three" and "four" would hold "one" too.
        let Layout::Measured(regions) = &source.extracted.layout else {
            unreachable!()
        };
        let (lines, reason) = chunk_lines(text, regions, &(0..text.len()), &(4..19));
        assert_eq!(lines_record(&lines), "30 10 50 10;10 30 25 10");
        assert_eq!(reason, Some("other_text_inside"));
    }

    #[test]
    fn one_rectangle_needs_a_passage_without_other_text_inside() {
        // Two columns: the passage runs from the left one into the right one.
        let text = "left top\n\nleft end\n\nright top\n\nright end";
        let left = [
            ("left top", [100, 100, 500, 210]),
            ("left end", [100, 300, 500, 410]),
        ];
        let mut lines = left.to_vec();
        lines.extend([
            ("right top", [700, 100, 1100, 210]),
            ("right end", [700, 300, 1100, 410]),
        ]);
        let source = page_of(text, &lines);
        let chunks = page_records(&source, 20);
        assert_eq!(chunks[0].0, "left top\n\nleft end\n\n");
        assert!(chunks[0].1.get("region_missing").is_none());
        // The middle two lines alone would enclose both others.
        let Layout::Measured(regions) = &source.extracted.layout else {
            unreachable!()
        };
        let (touched, reason) = chunk_lines(text, regions, &(0..text.len()), &(10..29));
        assert_eq!(touched.len(), 2);
        assert_eq!(reason, Some("other_text_inside"));
    }

    #[test]
    fn a_line_of_another_size_counts_when_it_reaches_into_the_passage() {
        let text = "cited\n\nother";
        let reason = |other: [u32; 4]| {
            let source = page_of(text, &[("cited", [720, 833, 1000, 945]), ("other", other)]);
            let Layout::Measured(regions) = &source.extracted.layout else {
                unreachable!()
            };
            chunk_lines(text, regions, &(0..text.len()), &(0..5)).1
        };
        // 36 points high. Its middle lies below the cited line.
        assert_eq!(reason([720, 861, 2000, 1195]), Some("other_text_inside"));
        // The next line of tight text, and the same line in another column.
        assert_eq!(reason([720, 930, 2000, 1042]), None);
        assert_eq!(reason([1100, 833, 2000, 945]), None);
        // Small text between the lines.
        assert_eq!(reason([800, 915, 900, 955]), Some("other_text_inside"));
    }

    #[test]
    fn text_outside_the_page_leaves_the_one_rectangle() {
        let text = "cited\n\nother";
        let mut source = page_of(text, &[("cited", [720, 833, 1000, 945])]);
        for (reason, expected) in [
            (RegionMissing::TextOutsidePage, None),
            (RegionMissing::RotatedText, Some("other_text_unplaced")),
        ] {
            let Layout::Measured(regions) = &mut source.extracted.layout else {
                unreachable!()
            };
            regions.gaps = vec![munarium_extract::RegionGap {
                start: 7,
                end: 12,
                reason,
            }];
            let (lines, seen) = chunk_lines(text, regions, &(0..text.len()), &(0..5));
            assert_eq!((lines.len(), seen), (1, expected));
        }
    }

    #[test]
    fn a_missing_position_is_named_and_never_filled_in() {
        let text = "know\n\nlost\n\nknow again";
        let mut source = page_of(
            text,
            &[
                ("know", [100, 100, 500, 210]),
                ("know again", [100, 500, 500, 610]),
            ],
        );
        // No record at all about the middle part.
        let chunks = page_records(&source, 6);
        assert_eq!(chunks[1].0, "lost\n\n");
        assert_eq!(chunks[1].1["region_missing"], "not_measured");
        assert!(chunks[1].1.get("lines").is_none());
        let whole = page_records(&source, 100);
        assert_eq!(whole[0].1["region_missing"], "not_measured");
        assert!(whole[0].1.get("lines").is_none());
        // With a recorded reason its neighbors keep their own lines only.
        if let Layout::Measured(regions) = &mut source.extracted.layout {
            regions.gaps.push(munarium_extract::RegionGap {
                start: 6,
                end: 10,
                reason: RegionMissing::RotatedText,
            });
        }
        let chunks = page_records(&source, 6);
        assert_eq!(chunks[1].1["region_missing"], "rotated_text");
        assert_eq!(chunks[0].1["region_missing"], "other_text_unplaced");
        assert_eq!(chunks[0].1["lines"], "10 10 40 11");
        // Recognized pages have no layout.
        source.extracted.layout = Layout::None;
        let chunks = page_records(&source, 100);
        assert_eq!(chunks[0].1["number"], 1);
        assert_eq!(chunks[0].1["region_missing"], "not_measured");
    }

    #[test]
    fn a_word_passage_names_a_page_only_when_it_lies_on_one() {
        let text = "First\n\nBefore after\n\nLast";
        let place = |layout: &Layout, chunk: Range<usize>| {
            let mut location = json!({});
            record_saved_page(&mut location, layout, chunk);
            location
        };
        let saved = Layout::LastSaved(vec![13, 19]);
        let on = |number: usize| json!({"page": {"number": number, "basis": "last_saved_layout"}});
        assert_eq!(place(&saved, 0..5), on(1));
        assert_eq!(place(&saved, 0..13), on(1));
        assert_eq!(place(&saved, 13..19), on(2));
        assert_eq!(place(&saved, 21..text.len()), on(3));
        assert_eq!(
            place(&saved, 7..19),
            json!({"page_missing": "several_pages"})
        );
        for reason in munarium_extract::PageMissing::ALL {
            assert_eq!(
                place(&Layout::NoPages(*reason), 0..5),
                json!({"page_missing": reason.as_str()})
            );
        }
        assert_eq!(place(&Layout::None, 0..5), json!({}));
    }

    #[test]
    fn coordinates_are_never_inferred_from_repeated_text_or_bad_offsets() {
        assert!(exact_slice("é🐈", 1..6, "🐈").is_err());
        assert!(exact_slice("é🐈", 2..7, "🐈").is_err());
        assert!(exact_slice("é🐈", 0..2, "é🐈").is_err());
        assert!(exact_slice("é🐈", 2..6, "🐈").is_ok());
        let plain = exact_chunks("text/plain", "a\nb", 3);
        assert!(plain[0].1["unit"].is_null());
        assert_eq!(plain[0].1["numbers"], json!([]));
        let code = exact_chunks("text/x-rust", "let a = 1;\r\n\r\nlet a = 1;", 12);
        assert_eq!(code[1].1["numbers"], json!([3]));
        assert_eq!(code[1].1["utf8_start"], 14);
        let packed = exact_chunks("text/x-rust", "one\r\n\r\ntwo", 50);
        assert_eq!(packed[0].0, "one\r\n\r\ntwo");
        assert_eq!(packed[0].1["line"], json!({ "start": 1, "end": 3 }));
        let csv = exact_chunks("text/csv", "a,\n,b", 50);
        assert_eq!(
            csv[1].1["cell"],
            json!({"sheet":"CSV","row":2,"column":2,"address":"B2","value_kind":"literal"})
        );
        assert_eq!(cell_address(28, 3), "AB3");
    }

    #[tokio::test]
    async fn exact_coverage_is_pinned_scoped_and_sensitive_to_forgery() {
        let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
            eprintln!("SKIPPED: MUNARIUM_TEST_DATABASE_URL is unset");
            return;
        };
        let tenant = format!("ix3-{}", uuid::Uuid::new_v4().simple());
        let store = munarium_store_pg::PgStore::connect(&url, &tenant)
            .await
            .unwrap();
        let pg = PgRetrieval::new(store.pool().clone(), &tenant);
        let collection = pg
            .ensure_collection("fixture", "notes@1", 0, &[], None)
            .await
            .unwrap();
        let bytes = "écho  \n\n  écho".as_bytes();
        let (source, hash, _) = pg
            .put_source("", "text/markdown", "notes.md", Some("notes@1"), bytes)
            .await
            .unwrap();
        pg.bind_source(&collection.id, &source, None).await.unwrap();

        let legacy = pg.build_index("notes@1", 2000, 0, false).await.unwrap();
        let (text, metadata): (String, Value) = sqlx::query_as(
            "SELECT c.text,p.metadata FROM index_chunks c JOIN chunk_provenance p
                USING (tenant_id,index_version_id,chunk_id)
             WHERE c.tenant_id=$1 AND c.index_version_id=$2",
        )
        .bind(&tenant)
        .bind(&legacy.id)
        .fetch_one(pg.pool())
        .await
        .unwrap();
        assert_eq!(text.as_bytes(), "écho\n\nécho".as_bytes());
        assert_eq!(
            metadata,
            json!({"location":null,"extraction_method":"text"})
        );
        assert_eq!(legacy.manifest["chunker"], "para@2");
        assert_eq!(
            pg.verify_index(&legacy.id).await.unwrap()["location_coverage"]["status"],
            "granularity unavailable"
        );

        let exact = pg.clone().with_exact_spans(2000);
        let exact_shape = exact.build_index("notes@1", 2000, 0, false).await.unwrap();
        assert_ne!(legacy.id, exact_shape.id);
        assert_eq!(
            exact.verify_index(&exact_shape.id).await.unwrap()["location_coverage"]["status"],
            "complete"
        );
        let build = exact
            .build_collection_index(&collection.id, 2000, 0, false)
            .await
            .unwrap();
        let hit = SearchHit {
            chunk_id: format!("{source}#0"),
            source_id: source.clone(),
            source_path: "unresolved".into(),
            source_content_hash: hash.clone(),
            text: "écho  ".into(),
            score: 1.0,
            lexical_rank: None,
            vector_rank: None,
            lexical_score: None,
            vector_distance: None,
            metadata: None,
        };
        let mut foreign_hit = hit.clone();
        foreign_hit.source_id = munarium_core::sources::source_id(&tenant, "elsewhere.md");
        let mut hits = [hit, foreign_hit];
        pg.enrich_chunk_provenance(&build.id, &mut hits)
            .await
            .unwrap();
        assert_eq!(hits[0].source_path, "notes.md");
        assert_eq!(
            hits[0].metadata.as_ref().unwrap()["location"]["unit"],
            "paragraph"
        );
        assert_eq!(hits[1].source_path, "unresolved");
        assert!(hits[1].metadata.is_none());
        let other_limit = pg
            .clone()
            .with_exact_spans(2100)
            .build_collection_index(&collection.id, 2100, 0, false)
            .await
            .unwrap();
        assert_ne!(build.id, other_limit.id);
        assert_eq!(
            exact.verify_collection_index(&build.id).await.unwrap()["location_coverage"]
                ["located_chunks"],
            2
        );

        let stranger = PgRetrieval::new(store.pool().clone(), &format!("{tenant}-other"));
        assert!(matches!(
            stranger.index_location_coverage(&build.id).await,
            Err(KernelError::NotFound { .. })
        ));
        let foreign_insert = sqlx::query(
            "INSERT INTO index_source_outcomes
             SELECT $2, index_version_id, source_id, source_hash, source_path, extraction_status,
               extraction_method, extracted_text_sha256, partial, chunk_count, located_count, span_sha256, extraction_gap
             FROM index_source_outcomes WHERE tenant_id=$1 AND index_version_id=$3",
        ).bind(&tenant).bind(&stranger.tenant_id).bind(&build.id).execute(pg.pool()).await;
        assert_eq!(
            foreign_insert
                .unwrap_err()
                .as_database_error()
                .unwrap()
                .code()
                .as_deref(),
            Some("23503")
        );

        pg.put_source(
            "",
            "text/markdown",
            "notes.md",
            Some("notes@1"),
            b"A replacement",
        )
        .await
        .unwrap();
        let pinned: String = sqlx::query_scalar(
            "SELECT source_hash FROM index_source_outcomes WHERE tenant_id=$1 AND index_version_id=$2 AND source_id=$3",
        ).bind(&tenant).bind(&build.id).bind(&source).fetch_one(pg.pool()).await.unwrap();
        assert_eq!(pinned, hash);
        assert_eq!(
            pg.index_location_coverage(&build.id).await.unwrap()["status"],
            "complete"
        );

        sqlx::query(
            "UPDATE chunk_provenance SET metadata=jsonb_set(metadata,'{location,utf8_start}','99999')
             WHERE tenant_id=$1 AND index_version_id=$2 AND chunk_id=$3",
        ).bind(&tenant).bind(&build.id).bind(format!("{source}#0")).execute(pg.pool()).await.unwrap();
        let report = pg.verify_collection_index(&build.id).await.unwrap();
        assert_eq!(report["location_coverage"]["status"], "incomplete");
        assert_eq!(report["location_coverage"]["invalid_sources"], 1);
        munarium_store_pg::source_retention::change(pg.pool(), &tenant, "notes.md", "deny")
            .await
            .unwrap();
        assert_eq!(
            pg.index_location_coverage(&build.id)
                .await
                .unwrap_err()
                .to_string(),
            munarium_store_pg::source_retention::denied().to_string()
        );
        assert_eq!(
            pg.index_location_coverage(&legacy.id)
                .await
                .unwrap_err()
                .to_string(),
            munarium_store_pg::source_retention::denied().to_string()
        );

        let failed = pg
            .ensure_collection("failed-workbook", "table@1", 0, &[], None)
            .await
            .unwrap();
        let (table, _, _) = pg
            .put_source(
                "",
                "application/vnd.ms-excel",
                "invalid.xls",
                Some("table@1"),
                b"not a workbook",
            )
            .await
            .unwrap();
        pg.bind_source(&failed.id, &table, None).await.unwrap();
        let index = exact
            .build_collection_index(&failed.id, 2000, 0, false)
            .await
            .unwrap();
        let report = pg.index_location_coverage(&index.id).await.unwrap();
        assert_eq!(report["status"], "incomplete");
        assert_eq!(
            report["extraction_gap_reasons"]["spreadsheet_isolation_unavailable"],
            1
        );
    }
}

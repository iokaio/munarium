// SPDX-License-Identifier: Apache-2.0
use std::io::Cursor;
use std::sync::Arc;

use calamine::{Data, DataRef, Ods, Reader, Xls, Xlsx};

use crate::workbook::{
    self, Bounds, Check, CACHE, CELL_LIMIT, COORDINATE, FORMULA, GRID_LIMIT, WORKBOOK,
};
use crate::{extract_err, Cancellation, Extracted, ExtractionMethod, ExtractorRegistry, PageSpan};
use munarium_core::Result;

/// Extracted text and the coordinates supported by its extraction method.
pub struct Located {
    pub extracted: Extracted,
    pub coordinates: Coordinates,
    /// A recognized part of the source had no extractable representation.
    pub partial: bool,
    /// Bounded reason code for a partial or refused workbook extraction.
    pub gap: Option<&'static str>,
}

#[derive(serde::Serialize, serde::Deserialize)]
pub enum Coordinates {
    Unknown,
    Paragraph,
    Line,
    Page,
    Cells(Vec<CellSpan>),
}

#[derive(serde::Serialize, serde::Deserialize)]
pub struct CellSpan {
    pub start: usize,
    pub end: usize,
    pub sheet: Arc<str>,
    pub row: u32,
    pub column: u32,
    pub value_kind: CellValueKind,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum CellValueKind {
    Literal,
    CachedFormula,
    Unknown,
}

impl CellValueKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Literal => "literal",
            Self::CachedFormula => "cached_formula",
            Self::Unknown => "unknown",
        }
    }
}

impl Located {
    pub fn unknown(extracted: Extracted) -> Self {
        Self {
            extracted,
            coordinates: Coordinates::Unknown,
            partial: false,
            gap: None,
        }
    }

    pub fn coordinate_bytes(&self) -> usize {
        let Coordinates::Cells(cells) = &self.coordinates else {
            return 0;
        };
        let mut previous = None;
        let names = cells.iter().fold(0usize, |size, cell| {
            let different = previous.is_none_or(|last| !Arc::ptr_eq(last, &cell.sheet));
            previous = Some(&cell.sheet);
            if different {
                size.saturating_add(cell.sheet.len())
            } else {
                size
            }
        });
        names.saturating_add(cells.capacity().saturating_mul(size_of::<CellSpan>()))
    }
}

impl ExtractorRegistry {
    /// The located profile preserves parser-supplied coordinates. File
    /// extensions supplement the declared type only for generic/text input.
    pub fn extract_located(
        &self,
        media_type: &str,
        path: &str,
        bytes: &[u8],
        cancel: &Cancellation,
    ) -> Located {
        let media = crate::normalized_media(media_type);
        let extension = path
            .rsplit_once('.')
            .map(|(_, ext)| ext.to_ascii_lowercase());
        let ext = extension.as_deref().unwrap_or_default();
        let generic = matches!(media.as_str(), "application/octet-stream" | "text/plain");
        let table = match media.as_str() {
            "text/csv" => "csv",
            "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet" => "xlsx",
            "application/vnd.ms-excel" => "xls",
            "application/vnd.oasis.opendocument.spreadsheet" => "ods",
            _ if generic => ext,
            _ => "",
        };
        if let Some(format) = WorkbookFormat::from_extension(table) {
            return self.workbook_worker.as_ref().map_or_else(
                || {
                    workbook_failure(
                        crate::FailureClass::IsolationFailed,
                        "spreadsheet_isolation_unavailable",
                    )
                },
                |worker| worker.run_workbook(format, bytes, cancel),
            );
        }
        if table == "csv" {
            return csv(bytes).map_or_else(
                |error| {
                    Located::unknown(Extracted::failed(
                        ExtractionMethod::Table,
                        crate::FailureClass::ParserFailed,
                        error.to_string(),
                    ))
                },
                Table::finish,
            );
        }

        let octet_text = media == "application/octet-stream"
            && !crate::looks_binary(bytes)
            && std::str::from_utf8(bytes).is_ok();
        let text_extension = media == "text/plain" || octet_text;
        let markdown = matches!(media.as_str(), "text/markdown" | "text/x-markdown")
            || (text_extension && matches!(ext, "md" | "markdown"));
        let code = is_code(&media, text_extension, ext);
        let typed_text = media == "application/javascript";
        let inferred_text = octet_text && (markdown || code);
        let parse_media = if typed_text || inferred_text {
            "text/plain"
        } else {
            &media
        };
        let mut extracted = self.extract_profile(parse_media, bytes, cancel, true);
        let coordinates = match extracted.method {
            ExtractionMethod::Docx => Coordinates::Paragraph,
            ExtractionMethod::PdfTextLayer | ExtractionMethod::Ocr
                if !extracted.pages.is_empty() =>
            {
                Coordinates::Page
            }
            ExtractionMethod::Text if markdown && !extracted.text.is_empty() => {
                extracted.pages = paragraphs(&extracted.text);
                Coordinates::Paragraph
            }
            ExtractionMethod::Text if code && !extracted.text.is_empty() => Coordinates::Line,
            _ => Coordinates::Unknown,
        };
        // The raster OCR profile can skip unreadable pages or stop at its
        // page limit. Its legacy result lists only the pages that yielded text.
        let partial = extracted.method == ExtractionMethod::Ocr
            || (matches!(coordinates, Coordinates::Page)
                && extracted.pages.iter().any(|p| p.start == p.end))
            || (extracted.method == ExtractionMethod::Text && std::str::from_utf8(bytes).is_err());
        Located {
            extracted,
            coordinates,
            partial,
            gap: None,
        }
    }
}

fn is_code(media: &str, generic: bool, extension: &str) -> bool {
    matches!(
        media,
        "application/json"
            | "application/xml"
            | "application/yaml"
            | "application/x-yaml"
            | "application/javascript"
            | "text/javascript"
            | "text/css"
            | "text/html"
            | "text/xml"
            | "text/x-python"
            | "text/x-rust"
            | "text/x-shellscript"
            | "text/x-c"
            | "text/x-c++"
            | "text/x-csrc"
            | "text/x-c++src"
            | "text/x-java-source"
    ) || (generic
        && matches!(
            extension,
            "rs" | "py"
                | "js"
                | "ts"
                | "jsx"
                | "tsx"
                | "go"
                | "java"
                | "kt"
                | "cs"
                | "c"
                | "cpp"
                | "h"
                | "hpp"
                | "sh"
                | "ps1"
                | "rb"
                | "php"
                | "sql"
                | "json"
                | "yaml"
                | "yml"
                | "toml"
                | "css"
                | "html"
                | "xml"
        ))
}

fn paragraphs(text: &str) -> Vec<PageSpan> {
    let mut spans = Vec::new();
    let mut offset = 0;
    let mut current: Option<PageSpan> = None;
    for line in text.split_inclusive('\n') {
        let content = line.trim_end_matches(['\r', '\n']);
        if content.trim().is_empty() {
            spans.extend(current.take());
        } else {
            let span = current.get_or_insert(PageSpan {
                number: spans.len() + 1,
                start: offset,
                end: offset,
            });
            span.end = offset + content.len();
        }
        offset += line.len();
    }
    spans.extend(current);
    spans
}

#[derive(Default)]
struct Table {
    text: String,
    spans: Vec<CellSpan>,
    gap: Option<&'static str>,
}

impl Table {
    fn cell(
        &mut self,
        sheet: &Arc<str>,
        row: u32,
        column: u32,
        value: &str,
        value_kind: CellValueKind,
    ) -> Check<()> {
        if value.trim().is_empty() {
            if value_kind == CellValueKind::CachedFormula {
                self.mark_gap(CACHE);
            }
            return Ok(());
        }
        // Bound the flattened representation, including metadata for tiny cells.
        if self.spans.len() as u64 >= CELL_LIMIT {
            return Err(workbook::Issue::Exceeded(
                munarium_limits::Limit::WorkbookCells,
                self.spans.len() as u64 + 1,
            ));
        }
        if self.text.len().saturating_add(value.len()) > 64 * 1024 * 1024 - 1 {
            return Err(GRID_LIMIT);
        }
        if !self.text.is_empty() {
            self.text.push('\n');
        }
        let start = self.text.len();
        self.text.push_str(value);
        self.spans.push(CellSpan {
            start,
            end: self.text.len(),
            sheet: Arc::clone(sheet),
            row,
            column,
            value_kind,
        });
        Ok(())
    }

    fn finish(self) -> Located {
        Located {
            extracted: Extracted::ok(self.text, ExtractionMethod::Table, Vec::new()),
            coordinates: Coordinates::Cells(self.spans),
            partial: self.gap.is_some(),
            gap: self.gap,
        }
    }

    fn mark_gap(&mut self, gap: workbook::Issue) {
        if matches!(gap, GRID_LIMIT | COORDINATE | workbook::Issue::Exceeded(..))
            || self.gap.is_none()
            || (gap == WORKBOOK && self.gap == Some(FORMULA.code()))
        {
            self.gap = Some(gap.code());
        }
    }

    fn workbook_cell(
        &mut self,
        sheet: &Arc<str>,
        position: (u32, u32),
        value: &str,
        kind: CellValueKind,
    ) -> Check<()> {
        let (row, column) = workbook::one_based(position)?;
        self.cell(sheet, row, column, value, kind)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WorkbookFormat {
    Xlsx,
    Xls,
    Ods,
}

impl WorkbookFormat {
    pub(crate) fn from_extension(extension: &str) -> Option<Self> {
        match extension {
            "xlsx" => Some(Self::Xlsx),
            "xls" => Some(Self::Xls),
            "ods" => Some(Self::Ods),
            _ => None,
        }
    }

    pub(crate) fn extension(self) -> &'static str {
        match self {
            Self::Xlsx => "xlsx",
            Self::Xls => "xls",
            Self::Ods => "ods",
        }
    }
}

pub(crate) fn parse_workbook(format: WorkbookFormat, bytes: &[u8]) -> Check<Located> {
    guard_workbook(|| match format {
        WorkbookFormat::Xlsx => read_xlsx(bytes, CELL_LIMIT),
        WorkbookFormat::Xls => {
            workbook::check_xls(bytes).and_then(|()| read_eager::<_, Xls<_>>(Cursor::new(bytes)))
        }
        WorkbookFormat::Ods => {
            workbook::check_ods(bytes).and_then(|()| read_eager::<_, Ods<_>>(Cursor::new(bytes)))
        }
    })
}

fn guard_workbook(read: impl FnOnce() -> Check<Table> + std::panic::UnwindSafe) -> Check<Located> {
    match std::panic::catch_unwind(read).unwrap_or(Err(WORKBOOK)) {
        Ok(table) => Ok(table.finish()),
        Err(workbook::Issue::Gap(code)) => {
            Ok(workbook_failure(crate::FailureClass::ParserFailed, code))
        }
        Err(issue) => Err(issue),
    }
}

pub(crate) fn workbook_failure(class: crate::FailureClass, gap: &'static str) -> Located {
    let mut result = Located::unknown(Extracted::failed(ExtractionMethod::Table, class, gap));
    result.partial = true;
    result.gap = Some(gap);
    result
}

fn read_eager<R: std::io::Read + std::io::Seek, W: Reader<R>>(input: R) -> Check<Table> {
    let mut workbook = W::new(input).map_err(|_| WORKBOOK)?;
    let mut table = Table::default();
    for sheet in workbook.sheet_names() {
        if sheet.is_empty() {
            table.mark_gap(WORKBOOK);
            continue;
        }
        let sheet: Arc<str> = sheet.into();
        let Ok(values) = workbook.worksheet_range(&sheet) else {
            table.mark_gap(WORKBOOK);
            continue;
        };
        let formulas = workbook.worksheet_formula(&sheet).ok();
        if formulas.is_none() {
            table.mark_gap(FORMULA);
        }
        if let Some(formulas) = &formulas {
            if let Some(origin) = formulas.start() {
                for (row, column, formula) in formulas.used_cells() {
                    if !formula.is_empty()
                        && matches!(
                            values.get_value(absolute(origin, row, column)?),
                            None | Some(Data::Empty)
                        )
                    {
                        table.mark_gap(CACHE);
                    }
                }
            }
        }
        if let Some(origin) = values.start() {
            for (row, column, value) in values.used_cells() {
                let position = absolute(origin, row, column)?;
                let kind = match &formulas {
                    Some(formulas)
                        if formulas.get_value(position).is_some_and(|f| !f.is_empty()) =>
                    {
                        CellValueKind::CachedFormula
                    }
                    Some(_) => CellValueKind::Literal,
                    None => CellValueKind::Unknown,
                };
                table.workbook_cell(&sheet, position, &value.to_string(), kind)?;
            }
        }
    }
    Ok(table)
}

fn absolute(origin: (u32, u32), row: usize, column: usize) -> Check<(u32, u32)> {
    let offset = |start: u32, delta: usize| {
        u32::try_from(delta)
            .ok()
            .and_then(|delta| start.checked_add(delta))
            .ok_or(COORDINATE)
    };
    Ok((offset(origin.0, row)?, offset(origin.1, column)?))
}

fn read_xlsx(bytes: &[u8], limit: u64) -> Check<Table> {
    let ranges = workbook::check_xlsx(bytes, limit)?;
    let mut book = Xlsx::new(Cursor::new(bytes)).map_err(|_| WORKBOOK)?;
    let mut table = Table::default();
    let mut remaining = limit;
    for name in book.sheet_names() {
        let Some(arrays) = ranges.get(&name) else {
            table.mark_gap(WORKBOOK);
            continue;
        };
        let limit = remaining;
        let sheet: Arc<str> = name.into();
        let Ok(mut reader) = book.worksheet_cells_reader(&sheet) else {
            table.mark_gap(WORKBOOK);
            continue;
        };
        let dimensions = reader.dimensions();
        let mut declared_bounds = Bounds::default();
        if let Err(gap) = declared_bounds
            .add(dimensions.start, limit)
            .and_then(|_| declared_bounds.add(dimensions.end, limit))
        {
            table.mark_gap(gap);
            continue;
        }
        let checkpoint = (table.text.len(), table.spans.len());
        let mut bounds = Bounds::default();
        let mut read = 0;
        let gap = loop {
            match reader.next_cell_with_formula_metadata() {
                Ok(Some(cell)) => {
                    if let Err(gap) = bounds.add(cell.pos, limit) {
                        break Some(gap);
                    }
                    let kind = if cell.formula.is_some()
                        || arrays.iter().any(|range| range.contains(cell.pos))
                    {
                        CellValueKind::CachedFormula
                    } else {
                        CellValueKind::Literal
                    };
                    if matches!(cell.value, DataRef::Empty) {
                        if kind == CellValueKind::CachedFormula {
                            table.mark_gap(CACHE);
                        }
                    } else {
                        table.workbook_cell(
                            &sheet,
                            cell.pos,
                            &Data::from(cell.value).to_string(),
                            kind,
                        )?;
                    }
                    read += 1;
                }
                Ok(None) => break None,
                Err(_) => break Some(FORMULA),
            }
        };
        if let Some(gap) = gap {
            drop(reader);
            // Retry value-only parsing independently. Keep the prefix whose
            // metadata was verified, skip the tail of the failing column,
            // and mark the remaining formula kinds unknown.
            let failure = if gap == FORMULA {
                xlsx_value_tail(&mut book, &mut table, &sheet, &mut bounds, read, limit)?
                    .unwrap_or(FORMULA)
            } else {
                gap
            };
            table.mark_gap(failure);
            if matches!(
                failure,
                GRID_LIMIT | COORDINATE | workbook::Issue::Exceeded(..)
            ) {
                table.text.truncate(checkpoint.0);
                table.spans.truncate(checkpoint.1);
            }
        }
        // A rejected sheet can have consumed the rest of the work budget.
        // Preflight already counted actual records across all unique targets.
        remaining -= declared_bounds
            .area(limit)?
            .max(bounds.area(limit).unwrap_or(limit));
    }
    Ok(table)
}

fn xlsx_value_tail(
    book: &mut Xlsx<Cursor<&[u8]>>,
    table: &mut Table,
    sheet: &Arc<str>,
    bounds: &mut Bounds,
    read: usize,
    limit: u64,
) -> Check<Option<workbook::Issue>> {
    let Ok(mut reader) = book.worksheet_cells_reader(sheet) else {
        return Ok(Some(WORKBOOK));
    };
    for _ in 0..read {
        if !matches!(reader.next_cell(), Ok(Some(_))) {
            return Ok(Some(WORKBOOK));
        }
    }
    let Ok(Some(affected)) = reader.next_cell() else {
        return Ok(Some(WORKBOOK));
    };
    if let Err(gap) = bounds.add(affected.get_position(), limit) {
        return Ok(Some(gap));
    }
    let affected_column = affected.get_position().1;
    loop {
        match reader.next_cell() {
            Ok(Some(cell)) => {
                let position = cell.get_position();
                if let Err(gap) = bounds.add(position, limit) {
                    return Ok(Some(gap));
                }
                if position.1 != affected_column && !matches!(cell.get_value(), DataRef::Empty) {
                    table.workbook_cell(
                        sheet,
                        position,
                        &Data::from(cell.get_value().clone()).to_string(),
                        CellValueKind::Unknown,
                    )?;
                }
            }
            Ok(None) => return Ok(None),
            Err(_) => return Ok(Some(WORKBOOK)),
        }
    }
}

/// CSV has one logical sheet. Quoted separators and line breaks belong to
/// the cell, and coordinate rows count records.
fn csv(bytes: &[u8]) -> Result<Table> {
    let text = std::str::from_utf8(bytes).map_err(|e| extract_err("CSV requires UTF-8", e))?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut table = Table::default();
    let sheet: Arc<str> = "CSV".into();
    let mut chars = text.chars().peekable();
    let mut row = 1;
    let mut column = 1;
    while chars.peek().is_some() {
        let mut value = String::new();
        if chars.next_if_eq(&'"').is_some() {
            loop {
                match chars.next() {
                    Some('"') if chars.next_if_eq(&'"').is_some() => value.push('"'),
                    Some('"') => break,
                    Some(ch) => value.push(ch),
                    None => return Err(extract_err("CSV", "unterminated quoted field")),
                }
            }
        } else {
            while let Some(ch) = chars.next_if(|ch| !matches!(ch, ',' | '\r' | '\n' | '"')) {
                value.push(ch);
            }
        }
        table
            .cell(&sheet, row, column, &value, CellValueKind::Literal)
            .map_err(|issue| match issue {
                workbook::Issue::Exceeded(id, received) => {
                    extract_err("table", id.refusal(id.max(), Some(received)))
                }
                workbook::Issue::Gap(_) => {
                    extract_err("table", "extracted text or cell count exceeds limits")
                }
            })?;
        match chars.next() {
            Some(',') => {
                column = column
                    .checked_add(1)
                    .ok_or_else(|| extract_err("CSV", COORDINATE.code()))?
            }
            Some(separator @ ('\r' | '\n')) => {
                if separator == '\r' {
                    chars.next_if_eq(&'\n');
                }
                row = row
                    .checked_add(1)
                    .ok_or_else(|| extract_err("CSV", COORDINATE.code()))?;
                column = 1;
            }
            None => break,
            Some(_) => return Err(extract_err("CSV", "unexpected character after field")),
        }
    }
    Ok(table)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ExtractionStatus;
    use std::io::Write;

    fn extract(media: &str, path: &str, bytes: &[u8]) -> Located {
        if let Some(format) = WorkbookFormat::from_extension(path.rsplit('.').next().unwrap_or(""))
        {
            return parse_workbook(format, bytes).unwrap_or_else(|issue| {
                workbook_failure(crate::FailureClass::ParserFailed, issue.code())
            });
        }
        ExtractorRegistry::new().extract_located(media, path, bytes, &Cancellation::new())
    }

    #[test]
    fn no_worker_records_a_gap_without_parsing_workbooks() {
        let located = ExtractorRegistry::new().extract_located(
            "application/vnd.ms-excel",
            "harbor.xls",
            b"fictional non-workbook",
            &Cancellation::new(),
        );
        assert_eq!(located.gap, Some("spreadsheet_isolation_unavailable"));
        assert_eq!(
            located.extracted.failure,
            Some(crate::FailureClass::IsolationFailed)
        );
    }

    #[test]
    fn markdown_blocks_and_code_keep_their_source_text() {
        let bytes = "écho\r\ncontinued\r\n \t\r\nsecond".as_bytes();
        let markdown = extract("application/octet-stream", "notes.md", bytes);
        assert!(matches!(markdown.coordinates, Coordinates::Paragraph));
        assert_eq!(markdown.extracted.text.as_bytes(), bytes);
        assert_eq!(
            markdown.extracted.pages,
            [
                PageSpan {
                    number: 1,
                    start: 0,
                    end: 16
                },
                PageSpan {
                    number: 2,
                    start: 22,
                    end: 28
                },
            ]
        );
        let code = extract("application/octet-stream", "notes.rs", bytes);
        assert!(matches!(code.coordinates, Coordinates::Line));
        assert_eq!(code.extracted.text.as_bytes(), bytes);
        let javascript = extract("application/javascript", "script", b"let harbor = 1;");
        assert!(matches!(javascript.coordinates, Coordinates::Line));
        assert_eq!(javascript.extracted.text, "let harbor = 1;");
        let binary = extract("application/octet-stream", "notes.rs", b"\0\x01");
        assert!(matches!(binary.coordinates, Coordinates::Unknown));
        assert!(binary.extracted.text.is_empty());
    }

    #[test]
    fn csv_quotes_and_blank_rows_preserve_cell_coordinates() {
        let csv = extract(
            "text/csv; charset=utf-8",
            "notes.csv",
            "\u{feff}a,\"é,\"\"q\"\"\r\nt\"\r\n\r\n,z".as_bytes(),
        );
        let Coordinates::Cells(cells) = csv.coordinates else {
            panic!("missing cells");
        };
        assert_eq!(csv.extracted.text, "a\né,\"q\"\r\nt\nz");
        assert_eq!(
            &csv.extracted.text[cells[1].start..cells[1].end],
            "é,\"q\"\r\nt"
        );
        assert_eq!(cells[1].sheet.as_ref(), "CSV");
        assert_eq!((cells[1].row, cells[1].column), (1, 2));
        assert_eq!((cells[2].row, cells[2].column), (3, 2));
        assert_eq!(
            extract("text/csv", "bad.csv", b"\"open").extracted.status,
            ExtractionStatus::Failed
        );
    }

    fn zipped(entries: &[(&str, &str)]) -> Vec<u8> {
        let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
        for &(name, data) in entries {
            zip.start_file(name, zip::write::SimpleFileOptions::default())
                .unwrap();
            zip.write_all(data.as_bytes()).unwrap();
        }
        zip.finish().unwrap().into_inner()
    }

    fn xlsx(sheet: &str) -> Vec<u8> {
        xlsx_sheets(sheet, None)
    }

    fn xlsx_sheets(sheet: &str, second: Option<(&str, &str)>) -> Vec<u8> {
        let shared = second.map_or("", |_| r#"<sheet name="Bay" sheetId="2" r:id="rId2"/>"#);
        let second_target = second.map(|(target, _)| format!(r#"<Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="{target}"/>"#)).unwrap_or_default();
        zipped(&[
            (
                "_rels/.rels",
                r#"<Relationships><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#,
            ),
            (
                "xl/workbook.xml",
                &format!(
                    r#"<workbook xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Harbor" sheetId="1" r:id="rId1"/>{shared}</sheets></workbook>"#
                ),
            ),
            (
                "xl/_rels/workbook.xml.rels",
                &format!(
                    r#"<Relationships><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/>{second_target}</Relationships>"#
                ),
            ),
            ("xl/worksheets/sheet1.xml", sheet),
            (
                "xl/worksheets/sheet2.xml",
                second.map_or("", |(_, xml)| xml),
            ),
        ])
    }

    #[test]
    fn workbook_panics_are_unreadable() {
        let workbook = guard_workbook(|| panic!("fixture parser failure")).unwrap();
        assert_eq!(workbook.gap, Some(WORKBOOK.code()));
        assert_eq!(
            workbook.extracted.failure,
            Some(crate::FailureClass::ParserFailed)
        );
    }

    #[test]
    fn xlsx_rejects_repeated_targets_and_combines_cell_counts() {
        let sheet = r#"<worksheet><sheetData><row r="1"><c r="A1"><v>1</v></c></row></sheetData></worksheet>"#;
        let alias = xlsx_sheets(sheet, Some((r"WORKSHEETS\SHEET1.XML", "")));
        assert!(matches!(read_xlsx(&alias, 10), Err(GRID_LIMIT)));
        let distinct = xlsx_sheets(sheet, Some(("worksheets/sheet2.xml", sheet)));
        assert!(matches!(read_xlsx(&distinct, 1), Err(GRID_LIMIT)));
        assert_eq!(read_xlsx(&distinct, 2).unwrap().text, "1\n1");
    }

    #[test]
    fn xlsx_shared_metadata_recognizes_cached_values_without_formula_translation() {
        let bytes = xlsx(
            r#"<worksheet><sheetData><row r="1"><c r="A1"><f t="shared" si="1"/><v>2</v></c></row></sheetData></worksheet>"#,
        );
        let workbook = parse_workbook(WorkbookFormat::Xlsx, &bytes).unwrap();
        let Coordinates::Cells(cells) = workbook.coordinates else {
            panic!("missing cells")
        };
        assert_eq!(cells[0].value_kind, CellValueKind::CachedFormula);
    }

    #[test]
    fn xlsx_caps_array_metadata_before_reading_cells() {
        let rows: String = (1..=65)
            .map(|r| {
                format!(
                    r#"<row r="{r}"><c r="A{r}"><f t="array" ref="A{r}">1</f><v>1</v></c></row>"#
                )
            })
            .collect();
        let sheet = format!("<worksheet><sheetData>{rows}</sheetData></worksheet>");
        assert!(matches!(read_xlsx(&xlsx(&sheet), 65), Err(GRID_LIMIT)));
    }

    #[test]
    fn xlsx_cells_use_the_sheet_and_cached_formula_values() {
        let bytes = xlsx(
            r#"<worksheet><sheetData><row r="3"><c r="B3" t="inlineStr"><is><t>Dock</t></is></c><c r="D3"><f>1+2</f><v>9</v></c><c r="E3"><f>4+5</f></c></row></sheetData></worksheet>"#,
        );
        let workbook = extract("application/octet-stream", "harbor.xlsx", &bytes);
        assert_eq!(
            workbook.extracted.status,
            ExtractionStatus::Ok,
            "{:?}",
            workbook.extracted.note
        );
        assert_eq!(workbook.extracted.text, "Dock\n9");
        let Coordinates::Cells(cells) = workbook.coordinates else {
            panic!("missing cells");
        };
        assert_eq!(cells[0].sheet.as_ref(), "Harbor");
        assert_eq!((cells[0].row, cells[0].column), (3, 2));
        assert_eq!(cells[0].value_kind, CellValueKind::Literal);
        assert_eq!((cells[1].row, cells[1].column), (3, 4));
        assert_eq!(cells[1].value_kind, CellValueKind::CachedFormula);
        assert!(workbook.partial);
        assert_eq!(workbook.gap, Some(CACHE.code()));
    }

    #[test]
    fn sparse_sheet_checks_declared_and_observed_dimensions() {
        // A six-cell rectangle stays harmless while exercising a smaller cap.
        for dimension in ["", r#"<dimension ref="A1:B3"/>"#] {
            let sheet = format!(
                r#"<worksheet>{dimension}<sheetData><row r="1"><c r="A1"><v>1</v></c></row><row r="3"><c r="B3"><v>3</v></c></row></sheetData></worksheet>"#
            );
            let bytes = xlsx(&sheet);
            let bounded = read_xlsx(&bytes, 5).unwrap().finish();
            assert_eq!(bounded.gap, Some(GRID_LIMIT.code()));
            assert!(bounded.extracted.text.is_empty());
            let accepted = read_xlsx(&bytes, 6).unwrap();
            assert_eq!(accepted.text, "1\n3");
        }
        assert_eq!(absolute((u32::MAX, 0), 1, 0), Err(COORDINATE));
    }

    #[test]
    fn eager_cells_keep_the_measured_refusal_at_the_first_excess_cell() {
        let sheet: Arc<str> = "Harbor".into();
        let mut table = Table::default();
        for row in 0..1_000_000 {
            table
                .workbook_cell(&sheet, (row, 0), "1", CellValueKind::Literal)
                .unwrap();
        }
        assert_eq!(table.spans.len(), 1_000_000);
        // Empty fields never consume a slot.
        table
            .workbook_cell(&sheet, (1_000_000, 0), " ", CellValueKind::Literal)
            .unwrap();
        let issue = table
            .workbook_cell(&sheet, (1_000_001, 0), "2", CellValueKind::Literal)
            .unwrap_err();
        assert_eq!(issue.code(), "spreadsheet_grid_limit");
        assert_eq!(
            issue,
            workbook::Issue::Exceeded(munarium_limits::Limit::WorkbookCells, 1_000_001)
        );
        assert_eq!(table.spans.len(), 1_000_000);
    }

    #[test]
    fn a_cell_with_an_unrepresentable_coordinate_is_not_emitted() {
        let sheet: Arc<str> = "Harbor".into();
        let mut table = Table::default();
        for position in [(u32::MAX, 0), (0, u32::MAX)] {
            let cell = calamine::Cell::new(position, Data::Int(1));
            let mut bounds = Bounds::default();
            assert_eq!(bounds.add(cell.get_position(), CELL_LIMIT), Err(COORDINATE));
            assert_eq!(
                table.workbook_cell(
                    &sheet,
                    cell.get_position(),
                    &cell.get_value().to_string(),
                    CellValueKind::Literal,
                ),
                Err(COORDINATE),
            );
        }
        assert!(table.text.is_empty());
        assert!(table.spans.is_empty());
    }

    #[test]
    fn a_formula_metadata_failure_preserves_unaffected_columns() {
        let bytes = xlsx(
            r#"<worksheet><sheetData><row r="1"><c r="A1"><v>1</v></c><c r="B1"><f t="shared">3</f><v>3</v></c><c r="C1"><v>4</v></c></row><row r="2"><c r="B2"><v>5</v></c><c r="C2"><v>6</v></c></row></sheetData></worksheet>"#,
        );
        let workbook = extract("application/octet-stream", "harbor.xlsx", &bytes);
        assert_eq!(workbook.gap, Some(FORMULA.code()));
        assert_eq!(workbook.extracted.text, "1\n4\n6");
        let Coordinates::Cells(cells) = workbook.coordinates else {
            panic!("missing cells")
        };
        assert_eq!(cells[1].value_kind, CellValueKind::Unknown);
        assert_eq!((cells[2].row, cells[2].column), (2, 3));
    }

    #[test]
    fn a_value_parse_failure_reports_an_unreadable_workbook() {
        let prefix = r#"<worksheet><sheetData><row r="1"><c r="A1"><v>1</v></c>"#;
        let incomplete = r#"<c r="C1" t="invalid"><v>3</v></c></row></sheetData></worksheet>"#;
        let formula = r#"<c r="B1"><f t="shared">2</f><v>2</v></c>"#;
        for formula in ["", formula] {
            let bytes = xlsx(&format!("{prefix}{formula}{incomplete}"));
            let workbook = extract("application/octet-stream", "harbor.xlsx", &bytes);
            assert_eq!(workbook.gap, Some(WORKBOOK.code()));
            assert_eq!(workbook.extracted.text, "1");
        }
    }

    #[test]
    fn xlsx_array_values_are_cited_as_formula_caches() {
        let bytes = xlsx(
            r#"<worksheet><sheetData><row r="1"><c r="A1"><f t="array" ref="A1:B1">ROW(A1:B1)</f><v>9</v></c><c r="B1"><v>8</v></c></row></sheetData></worksheet>"#,
        );
        let workbook = extract("application/octet-stream", "harbor.xlsx", &bytes);
        assert_eq!(workbook.extracted.text, "9\n8");
        let Coordinates::Cells(cells) = workbook.coordinates else {
            panic!("missing cells")
        };
        assert!(cells
            .iter()
            .all(|cell| cell.value_kind == CellValueKind::CachedFormula));
    }

    #[test]
    fn ods_fixture_retains_cell_and_cached_value() {
        let bytes = zipped(&[
            ("mimetype", "application/vnd.oasis.opendocument.spreadsheet"),
            (
                "META-INF/manifest.xml",
                r#"<manifest:manifest xmlns:manifest="urn:oasis:names:tc:opendocument:xmlns:manifest:1.0"/>"#,
            ),
            (
                "content.xml",
                r#"<office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:table="urn:oasis:names:tc:opendocument:xmlns:table:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0"><office:body><office:spreadsheet><table:table table:name="Harbor"><table:table-row><table:table-cell/><table:table-cell office:value-type="float" office:value="9" table:formula="of:=1+2"/></table:table-row></table:table></office:spreadsheet></office:body></office:document-content>"#,
            ),
        ]);
        let workbook = extract(
            "application/vnd.oasis.opendocument.spreadsheet",
            "harbor.ods",
            &bytes,
        );
        assert_eq!(workbook.extracted.text, "9");
        let Coordinates::Cells(cells) = workbook.coordinates else {
            panic!("missing cells")
        };
        assert_eq!(
            (cells[0].sheet.as_ref(), cells[0].row, cells[0].column),
            ("Harbor", 1, 2)
        );
        assert_eq!(cells[0].value_kind, CellValueKind::CachedFormula);
    }

    #[test]
    fn xls_fixture_retains_sheet_and_cell_after_preflight() {
        fn write_record(stream: &mut Vec<u8>, tag: u16, bytes: &[u8]) {
            stream.extend_from_slice(&tag.to_le_bytes());
            stream.extend_from_slice(&(bytes.len() as u16).to_le_bytes());
            stream.extend_from_slice(bytes);
        }
        let mut stream = Vec::new();
        let mut sheet = vec![0, 0, 0, 0, 0, 0, 6, 0];
        sheet.extend_from_slice(b"Harbor");
        write_record(&mut stream, 0x0809, &[0, 6, 5, 0]);
        let offset = (stream.len() + 4 + sheet.len() + 4) as u32;
        sheet[..4].copy_from_slice(&offset.to_le_bytes());
        write_record(&mut stream, 0x0085, &sheet);
        write_record(&mut stream, 0x000a, &[]);
        write_record(&mut stream, 0x0809, &[0, 6, 0x10, 0]);
        let mut number = vec![2, 0, 1, 0, 0, 0];
        number.extend_from_slice(&9.0f64.to_le_bytes());
        write_record(&mut stream, 0x0203, &number);
        write_record(&mut stream, 0x000a, &[]);
        let mut compound = cfb::CompoundFile::create(Cursor::new(Vec::new())).unwrap();
        compound
            .create_stream("/Workbook")
            .unwrap()
            .write_all(&stream)
            .unwrap();
        let bytes = compound.into_inner().into_inner();
        assert_eq!(workbook::check_xls_grid(&bytes, 0), Err(GRID_LIMIT));
        assert_eq!(workbook::check_xls_grid(&bytes, 1), Ok(()));
        let workbook = extract("application/vnd.ms-excel", "harbor.xls", &bytes);
        assert_eq!(
            workbook.extracted.text, "9",
            "{:?}",
            workbook.extracted.note
        );
        let Coordinates::Cells(cells) = workbook.coordinates else {
            panic!("missing cells")
        };
        assert_eq!(
            (cells[0].sheet.as_ref(), cells[0].row, cells[0].column),
            ("Harbor", 3, 2)
        );
    }
}

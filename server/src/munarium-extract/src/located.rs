// SPDX-License-Identifier: Apache-2.0
use std::io::Cursor;
use std::sync::Arc;

use calamine::{Data, Ods, Reader, Xls, Xlsx};

use crate::{extract_err, Cancellation, Extracted, ExtractionMethod, ExtractorRegistry, PageSpan};
use munarium_core::Result;

/// Extracted text and the coordinates supported by its extraction method.
pub struct Located {
    pub extracted: Extracted,
    pub coordinates: Coordinates,
    /// A recognized part of the source had no extractable representation.
    pub partial: bool,
}

pub enum Coordinates {
    Unknown,
    Paragraph,
    Line,
    Page,
    Cells(Vec<CellSpan>),
}

pub struct CellSpan {
    pub start: usize,
    pub end: usize,
    pub sheet: Arc<str>,
    pub row: u32,
    pub column: u32,
    pub cached_formula: bool,
}

impl Located {
    pub fn unknown(extracted: Extracted) -> Self {
        Self {
            extracted,
            coordinates: Coordinates::Unknown,
            partial: false,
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
        let workbook = Cursor::new(bytes);
        let data = match table {
            "csv" => Some(csv(bytes)),
            "xlsx" => {
                Some(check_archive(bytes).and_then(|()| read_workbook::<_, Xlsx<_>>(workbook)))
            }
            "xls" => Some(read_workbook::<_, Xls<_>>(workbook)),
            "ods" => Some(check_archive(bytes).and_then(|()| read_workbook::<_, Ods<_>>(workbook))),
            _ => None,
        };
        if let Some(data) = data {
            return data.map_or_else(
                |e| {
                    Located::unknown(Extracted::failed(
                        ExtractionMethod::Table,
                        crate::FailureClass::ParserFailed,
                        e.to_string(),
                    ))
                },
                Table::finish,
            );
        }

        let mut extracted = self.extract_profile(&media, bytes, cancel, true);
        let coordinates = match extracted.method {
            ExtractionMethod::Docx => Coordinates::Paragraph,
            ExtractionMethod::PdfTextLayer | ExtractionMethod::Ocr
                if !extracted.pages.is_empty() =>
            {
                Coordinates::Page
            }
            ExtractionMethod::Text
                if matches!(media.as_str(), "text/markdown" | "text/x-markdown")
                    || (generic && matches!(ext, "md" | "markdown")) =>
            {
                extracted.pages = paragraphs(&extracted.text);
                Coordinates::Paragraph
            }
            ExtractionMethod::Text if is_code(&media, generic, ext) => Coordinates::Line,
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
    partial: bool,
}

impl Table {
    fn cell(
        &mut self,
        sheet: &Arc<str>,
        row: u32,
        column: u32,
        value: &str,
        cached_formula: bool,
    ) -> Result<()> {
        if value.trim().is_empty() {
            self.partial |= cached_formula;
            return Ok(());
        }
        // Bound the flattened representation, including metadata for tiny cells.
        if self.spans.len() >= 1_000_000
            || self.text.len().saturating_add(value.len()) > 64 * 1024 * 1024 - 1
        {
            return Err(extract_err(
                "table",
                "extracted text or cell count exceeds limits",
            ));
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
            cached_formula,
        });
        Ok(())
    }

    fn finish(self) -> Located {
        Located {
            extracted: Extracted::ok(self.text, ExtractionMethod::Table, Vec::new()),
            coordinates: Coordinates::Cells(self.spans),
            partial: self.partial,
        }
    }
}

fn read_workbook<R: std::io::Read + std::io::Seek, W: Reader<R>>(input: R) -> Result<Table> {
    let mut workbook =
        W::new(input).map_err(|_| extract_err("workbook", "cannot open workbook"))?;
    let mut table = Table::default();
    for sheet in workbook.sheet_names() {
        if sheet.is_empty() {
            table.partial = true;
            continue;
        }
        let sheet: Arc<str> = sheet.into();
        let (Ok(values), Ok(formulas)) = (
            workbook.worksheet_range(&sheet),
            workbook.worksheet_formula(&sheet),
        ) else {
            table.partial = true;
            continue;
        };
        if let Some((top, left)) = formulas.start() {
            for (row, column, formula) in formulas.used_cells() {
                if !formula.is_empty()
                    && matches!(
                        values.get_value((top + row as u32, left + column as u32)),
                        None | Some(Data::Empty)
                    )
                {
                    table.partial = true;
                }
            }
        }
        if let Some((top, left)) = values.start() {
            for (row, column, value) in values.used_cells() {
                let position = (top + row as u32, left + column as u32);
                let cached_formula = formulas.get_value(position).is_some_and(|f| !f.is_empty());
                table.cell(
                    &sheet,
                    position.0 + 1,
                    position.1 + 1,
                    &value.to_string(),
                    cached_formula,
                )?;
            }
        }
    }
    Ok(table)
}

fn check_archive(bytes: &[u8]) -> Result<()> {
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes))
        .map_err(|_| extract_err("workbook", "invalid workbook ZIP"))?;
    let mut size = 0u64;
    for index in 0..archive.len() {
        let entry = archive
            .by_index_raw(index)
            .map_err(|_| extract_err("workbook", "invalid workbook ZIP entry"))?;
        size = size.saturating_add(entry.size());
        if size > 128 * 1024 * 1024 {
            return Err(extract_err("workbook", "uncompressed ZIP exceeds 128 MiB"));
        }
    }
    Ok(())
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
        table.cell(&sheet, row, column, &value, false)?;
        match chars.next() {
            Some(',') => column += 1,
            Some(separator @ ('\r' | '\n')) => {
                if separator == '\r' {
                    chars.next_if_eq(&'\n');
                }
                row += 1;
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
        ExtractorRegistry::new().extract_located(media, path, bytes, &Cancellation::new())
    }

    #[test]
    fn markdown_blocks_and_code_keep_their_source_text() {
        let bytes = "écho\r\ncontinued\r\n \t\r\nsecond".as_bytes();
        let markdown = extract("text/plain", "notes.md", bytes);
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
        let code = extract("text/plain", "notes.rs", bytes);
        assert!(matches!(code.coordinates, Coordinates::Line));
        assert_eq!(code.extracted.text.as_bytes(), bytes);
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

    #[test]
    fn xlsx_cells_use_the_sheet_and_cached_formula_values() {
        let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
        for (name, data) in [
            (
                "_rels/.rels",
                r#"<Relationships><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#,
            ),
            (
                "xl/workbook.xml",
                r#"<workbook xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Harbor" sheetId="1" r:id="rId1"/></sheets></workbook>"#,
            ),
            (
                "xl/_rels/workbook.xml.rels",
                r#"<Relationships><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/></Relationships>"#,
            ),
            (
                "xl/worksheets/sheet1.xml",
                r#"<worksheet><sheetData><row r="3"><c r="B3" t="inlineStr"><is><t>Dock</t></is></c><c r="D3"><f>1+2</f><v>9</v></c><c r="E3"><f>4+5</f></c></row></sheetData></worksheet>"#,
            ),
        ] {
            zip.start_file(name, zip::write::SimpleFileOptions::default())
                .unwrap();
            zip.write_all(data.as_bytes()).unwrap();
        }
        let bytes = zip.finish().unwrap().into_inner();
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
        assert!(!cells[0].cached_formula);
        assert_eq!((cells[1].row, cells[1].column), (3, 4));
        assert!(cells[1].cached_formula);
        assert!(workbook.partial);
    }
}

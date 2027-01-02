// SPDX-License-Identifier: Apache-2.0

pub mod calendar;
use calendar::Calendar;

/// A validated CSV artifact with a byte offset every 64 data records. Sparse
/// offsets keep even a table of single-byte NULL records cheap to index.
pub struct VerifiedCsvTable {
    text: String,
    offsets: Vec<u32>,
    total: usize,
}

const INDEX_STRIDE: usize = 64;

impl VerifiedCsvTable {
    /// Number of data records, excluding the header.
    pub fn total(&self) -> usize {
        self.total
    }

    pub fn parse(bytes: Vec<u8>, width: usize) -> Result<Self, String> {
        let text =
            String::from_utf8(bytes).map_err(|e| format!("sealed CSV is not valid UTF-8: {e}"))?;
        if text.is_empty() {
            return Err("sealed CSV is empty; expected a header record".into());
        }
        let mut pos = parse_record(&text, 0, width, None)
            .map_err(|detail| format!("malformed CSV header: {detail}"))?;
        let mut total = 0usize;
        let mut offsets = Vec::new();
        while pos < text.len() {
            if total.is_multiple_of(INDEX_STRIDE) {
                offsets.push(u32::try_from(pos).map_err(|_| "sealed CSV offset is too large")?);
            }
            pos = parse_record(&text, pos, width, None)
                .map_err(|detail| format!("malformed CSV row {}: {detail}", total + 1))?;
            total += 1;
        }
        Ok(Self {
            text,
            offsets,
            total,
        })
    }

    pub fn resident_bytes(&self) -> usize {
        self.text.capacity() + self.offsets.capacity() * size_of::<u32>()
    }

    /// Estimate the page before constructing maps and their JSON reply.
    /// Use the surrounding sparse offsets so this scans no more than the page.
    pub fn page_bytes(&self, from: usize, limit: usize, columns: &[&str]) -> usize {
        let count = limit.min(self.total.saturating_sub(from));
        if count == 0 {
            return 0;
        }
        let start = self.offsets[from / INDEX_STRIDE] as usize;
        let end = self
            .offsets
            .get((from + count).div_ceil(INDEX_STRIDE))
            .map_or(self.text.len(), |n| *n as usize);
        let row = columns
            .iter()
            .fold(size_of::<serde_json::Value>(), |n, col| {
                n.saturating_add(size_of::<(String, serde_json::Value)>())
                    .saturating_add(col.len().saturating_mul(2))
                    .saturating_add(escape_bytes(col))
                    .saturating_add(8)
            });
        (end - start)
            .saturating_mul(2)
            .saturating_add(escape_bytes(&self.text[start..end]))
            .saturating_add(count.saturating_mul(row))
    }

    pub fn page(
        &self,
        from: usize,
        limit: usize,
        columns: &[&str],
    ) -> Result<Vec<serde_json::Value>, String> {
        if from >= self.total {
            return Ok(Vec::new());
        }
        let mut pos = self.offsets[from / INDEX_STRIDE] as usize;
        for _ in 0..from % INDEX_STRIDE {
            pos = parse_record(&self.text, pos, columns.len(), None)?;
        }
        let count = limit.min(self.total - from);
        let mut rows = Vec::with_capacity(count);
        let mut cells = Vec::with_capacity(columns.len());
        for _ in 0..count {
            pos = parse_record(&self.text, pos, columns.len(), Some(&mut cells))?;
            let row: serde_json::Map<_, _> = columns
                .iter()
                .zip(cells.drain(..))
                .map(|(name, cell)| {
                    let value = cell.map_or(serde_json::Value::Null, serde_json::Value::String);
                    ((*name).to_string(), value)
                })
                .collect();
            rows.push(serde_json::Value::Object(row));
        }
        Ok(rows)
    }
}

/// The bytes that JSON adds to a text to escape its characters.
fn escape_bytes(text: &str) -> usize {
    text.bytes()
        .map(|b| match b {
            b'"' | b'\\' | 8 | b'\t' | b'\n' | 12 | b'\r' => 1,
            0..=0x1f => 5,
            _ => 0,
        })
        .sum()
}

/// A compute request distinguishes invalid evidence from a different seal.
#[derive(Debug, Eq, PartialEq)]
pub enum CsvIndexError {
    Malformed,
    HeaderMismatch,
    TooManyRows,
}

/// Validate the same records as paging, but require the exact header.
/// The returned offsets include an end sentinel, so random access never
/// needs to scan preceding rows. The String reuses the input allocation.
pub fn index_csv(
    bytes: Vec<u8>,
    columns: &[&str],
    max_rows: usize,
) -> Result<(String, Vec<u32>), CsvIndexError> {
    index_csv_with_calendar(bytes, columns, max_rows, &mut Calendar::default())
}

/// Use observations only after successful validation of the entire artifact.
pub fn index_csv_with_calendar(
    bytes: Vec<u8>,
    columns: &[&str],
    max_rows: usize,
    calendar: &mut Calendar,
) -> Result<(String, Vec<u32>), CsvIndexError> {
    use CsvIndexError::{HeaderMismatch, Malformed, TooManyRows};
    let text = String::from_utf8(bytes).map_err(|_| Malformed)?;
    if text.is_empty() || text.len() > u32::MAX as usize {
        return Err(Malformed);
    }
    let width = columns.len();
    let mut pos = parse_record(&text, 0, width, None).map_err(|_| HeaderMismatch)?;
    // At most two bytes per original byte for escaped quotes, plus
    // delimiters and CRLF. Bound allocation before decoding any fields.
    let max_header = columns.iter().fold(2usize, |n, name| {
        n.saturating_add(3)
            .saturating_add(name.len().saturating_mul(2))
    });
    if pos > max_header {
        return Err(HeaderMismatch);
    }
    let mut header = Vec::with_capacity(width);
    parse_record(&text, 0, width, Some(&mut header)).map_err(|_| Malformed)?;
    if !header
        .iter()
        .map(Option::as_deref)
        .eq(columns.iter().copied().map(Some))
    {
        return Err(HeaderMismatch);
    }
    let mut offsets = vec![pos as u32];
    while pos < text.len() {
        if offsets.len() > max_rows {
            return Err(TooManyRows);
        }
        pos = parse_observed(&text, pos, width, None, Some(calendar)).map_err(|_| Malformed)?;
        offsets.push(pos as u32);
    }
    Ok((text, offsets))
}

/// Parse one record. Field boundaries are ASCII, so positions into the
/// already validated UTF-8 text are character boundaries. An empty unquoted
/// field is NULL, independent of how any other field is written.
fn parse_record(
    text: &str,
    pos: usize,
    width: usize,
    out: Option<&mut Vec<Option<String>>>,
) -> Result<usize, String> {
    parse_observed(text, pos, width, out, None)
}

fn parse_observed(
    text: &str,
    mut pos: usize,
    width: usize,
    mut out: Option<&mut Vec<Option<String>>>,
    mut calendar: Option<&mut Calendar>,
) -> Result<usize, String> {
    let bytes = text.as_bytes();
    let mut fields = 0;
    loop {
        let quoted = bytes.get(pos) == Some(&b'"');
        let (start, end) = if quoted {
            pos += 1;
            let start = pos;
            let end = loop {
                match bytes.get(pos) {
                    Some(b'"') if bytes.get(pos + 1) == Some(&b'"') => pos += 2,
                    Some(b'"') => break pos,
                    Some(_) => pos += 1,
                    None => return Err("unterminated quoted field".into()),
                }
            };
            pos += 1;
            (start, end)
        } else {
            let start = pos;
            while let Some(byte) = bytes.get(pos) {
                match byte {
                    b',' | b'\n' | b'\r' => break,
                    b'"' => return Err("quote inside unquoted field".into()),
                    _ => pos += 1,
                }
            }
            (start, pos)
        };
        if let Some(calendar) = calendar.as_deref_mut() {
            calendar.observe(fields, (quoted || start != end).then(|| &text[start..end]));
        }
        if let Some(cells) = out.as_deref_mut() {
            let field = &text[start..end];
            let value = if quoted {
                Some(field.replace("\"\"", "\""))
            } else {
                (!field.is_empty()).then(|| field.to_string())
            };
            cells.push(value);
        }
        fields += 1;
        match bytes.get(pos) {
            Some(b',') => pos += 1,
            Some(b'\n') => {
                pos += 1;
                break;
            }
            Some(b'\r') if bytes.get(pos + 1) == Some(&b'\n') => {
                pos += 2;
                break;
            }
            None => break,
            Some(b'\r') => return Err("bare carriage return outside quoted field".into()),
            Some(_) => return Err("unexpected character after closing quote".into()),
        }
    }
    if fields != width {
        return Err(format!("expected {width} columns, found {fields}"));
    }
    Ok(pos)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_page_is_never_larger_than_its_estimate() {
        for cell in ["\u{1}", "\\", "\n", "\"\"", "ab", "é"] {
            let csv = format!(
                "\"c\u{1}\"\n{}",
                format!("\"{}\"\n", cell.repeat(50)).repeat(300)
            );
            let table = VerifiedCsvTable::parse(csv.into_bytes(), 1).unwrap();
            let rows = table.page(10, 200, &["c\u{1}"]).unwrap();
            let cells: usize = rows
                .iter()
                .map(|r| r["c\u{1}"].as_str().unwrap().len())
                .sum();
            let json = serde_json::to_vec(&rows).unwrap().len();
            let most = table.page_bytes(10, 200, &["c\u{1}"]);
            assert!(cells + json <= most, "{cell:?}: {cells} + {json} > {most}");
        }
    }

    #[test]
    fn evidence_csv_page_seeks_across_sparse_offsets() {
        let csv = format!(
            "text\n{}\"marker\"\n\n\"\"\n",
            "\n".repeat(2 * INDEX_STRIDE)
        );
        let table = VerifiedCsvTable::parse(csv.into_bytes(), 1).unwrap();
        assert_eq!(table.offsets.len(), 3);
        assert_eq!(table.total, 2 * INDEX_STRIDE + 3);
        let rows = table.page(2 * INDEX_STRIDE - 1, 4, &["text"]).unwrap();
        assert_eq!(
            rows,
            [
                serde_json::json!({"text": null}),
                serde_json::json!({"text": "marker"}),
                serde_json::json!({"text": null}),
                serde_json::json!({"text": ""}),
            ]
        );
        assert!(table.page(usize::MAX, 1, &["text"]).unwrap().is_empty());
    }

    #[test]
    fn compute_checks_the_header_and_indexes_complete_records() {
        let input = b"\"a\"\"b\",c\r\n\"x\ny\",\n,\"\"";
        let (text, offsets) = index_csv(input.to_vec(), &["a\"b", "c"], 2).unwrap();
        assert_eq!(text.as_bytes(), input);
        assert_eq!(offsets, [10, 17, 20]);
        assert_eq!(
            index_csv(input.to_vec(), &["c", "a\"b"], 2),
            Err(CsvIndexError::HeaderMismatch)
        );
        assert_eq!(
            index_csv(input.to_vec(), &["a\"b", "c"], 1),
            Err(CsvIndexError::TooManyRows)
        );
    }

    fn parse_row(line: &str, cols: usize) -> Result<Vec<Option<String>>, String> {
        let mut out = Vec::new();
        let next = parse_record(line, 0, cols, Some(&mut out))?;
        assert_eq!(next, line.len());
        Ok(out)
    }

    #[test]
    fn csv_rows_split_on_the_canonical_form() {
        let s = |v: &str| Some(v.to_string());
        assert_eq!(parse_row("a,b,c", 3).unwrap(), vec![s("a"), s("b"), s("c")]);
        assert_eq!(parse_row("a,,c", 3).unwrap(), vec![s("a"), None, s("c")]);
        assert_eq!(
            parse_row(r#"a,"",c"#, 3).unwrap(),
            vec![s("a"), s(""), s("c")]
        );
        // A quoted comma is one cell, not two — the difference between
        // "Acme, Inc" being one counterparty and two.
        assert_eq!(
            parse_row(r#"a,"b,still b",c"#, 3).unwrap(),
            vec![s("a"), s("b,still b"), s("c")]
        );
        // Doubled quotes are one literal quote.
        assert_eq!(
            parse_row(r#""say ""hi""",z"#, 2).unwrap(),
            vec![s(r#"say "hi""#), s("z")]
        );
        // Trailing unquoted empty cell is NULL; trailing quoted empty cell is "".
        assert_eq!(parse_row("a,", 2).unwrap(), vec![s("a"), None]);
        assert_eq!(parse_row(r#"a,"""#, 2).unwrap(), vec![s("a"), s("")]);
        // CRLF record terminator is accepted; malformed syntax is refused.
        assert_eq!(
            parse_row("\"a\r\nb\",\"\"\r\n", 2).unwrap(),
            vec![s("a\r\nb"), s("")]
        );
        assert!(parse_row(r#"a"b,c"#, 2).is_err());
        assert!(parse_row(r#""a"b,c"#, 2).is_err());
        assert!(parse_row("a\rb,c", 2).is_err());
    }
}

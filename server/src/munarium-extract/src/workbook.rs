// SPDX-License-Identifier: Apache-2.0
//! Preflight eager workbook readers before they allocate dense ranges.
use std::collections::BTreeSet;
use std::io::{BufRead, BufReader, Cursor, Read};

use quick_xml::events::{BytesStart, Event};

pub(crate) const CELL_LIMIT: u64 = 1_000_000;
const XLS_BYTES: u64 = 32 * 1024 * 1024;
const ARCHIVE_BYTES: u64 = 128 * 1024 * 1024;
const EXPANDED_VALUES: u64 = 64 * 1024 * 1024;

pub(crate) const GRID_LIMIT: &str = "spreadsheet_grid_limit";
pub(crate) const COORDINATE: &str = "spreadsheet_invalid_coordinate";
pub(crate) const WORKBOOK: &str = "spreadsheet_unreadable";
pub(crate) const FORMULA: &str = "spreadsheet_formula_unavailable";
pub(crate) const CACHE: &str = "spreadsheet_formula_cache_missing";

pub(crate) type Check<T> = std::result::Result<T, &'static str>;

type Position = (u32, u32);

#[derive(Default)]
pub(crate) struct Bounds(Option<(Position, Position)>);

impl Bounds {
    pub(crate) fn add(&mut self, position: (u32, u32), limit: u64) -> Check<u64> {
        one_based(position)?;
        let (min, max) = self.0.get_or_insert((position, position));
        min.0 = min.0.min(position.0);
        min.1 = min.1.min(position.1);
        max.0 = max.0.max(position.0);
        max.1 = max.1.max(position.1);
        grid(
            u64::from(max.0 - min.0) + 1,
            u64::from(max.1 - min.1) + 1,
            limit,
        )
    }
}

fn grid(rows: u64, columns: u64, limit: u64) -> Check<u64> {
    rows.checked_mul(columns)
        .filter(|&area| area <= limit)
        .ok_or(GRID_LIMIT)
}

pub(crate) fn one_based((row, column): (u32, u32)) -> Check<(u32, u32)> {
    Ok((
        row.checked_add(1).ok_or(COORDINATE)?,
        column.checked_add(1).ok_or(COORDINATE)?,
    ))
}

pub(crate) fn archive(bytes: &[u8]) -> Check<zip::ZipArchive<Cursor<&[u8]>>> {
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes)).map_err(|_| WORKBOOK)?;
    let mut size = 0u64;
    for index in 0..archive.len() {
        let entry = archive.by_index_raw(index).map_err(|_| WORKBOOK)?;
        size = size
            .checked_add(entry.size())
            .filter(|&n| n <= ARCHIVE_BYTES)
            .ok_or(GRID_LIMIT)?;
    }
    Ok(archive)
}

pub(crate) fn check_xls(bytes: &[u8]) -> Check<()> {
    check_xls_grid(bytes, CELL_LIMIT)
}

pub(crate) fn check_xls_grid(bytes: &[u8], cell_limit: u64) -> Check<()> {
    if bytes.len() as u64 > XLS_BYTES {
        return Err(GRID_LIMIT);
    }
    let mut file = cfb::CompoundFile::open(Cursor::new(bytes)).map_err(|_| WORKBOOK)?;
    let name = if file.is_stream("/Workbook") {
        "/Workbook"
    } else {
        "/Book"
    };
    let stream = file.open_stream(name).map_err(|_| WORKBOOK)?;
    if stream.len() > XLS_BYTES {
        return Err(GRID_LIMIT);
    }
    let mut workbook = Vec::new();
    stream
        .take(XLS_BYTES + 1)
        .read_to_end(&mut workbook)
        .map_err(|_| WORKBOOK)?;
    if workbook.len() as u64 > XLS_BYTES {
        return Err(GRID_LIMIT);
    }

    // BIFF stores worksheet offsets in the workbook globals. Validate every
    // sheet before Xls::new reads any of them, including undeclared positions.
    let mut remaining = workbook.as_slice();
    let mut offsets = BTreeSet::new();
    let mut sst: Option<&[u8]> = None;
    let mut sst_bytes = 0u64;
    let mut continued = false;
    let mut in_sst = false;
    while !remaining.is_empty() {
        let (tag, data) = record(&mut remaining)?;
        match tag {
            0x0085 => {
                let offset =
                    u32::from_le_bytes(data.first_chunk().copied().ok_or(WORKBOOK)?) as usize;
                if !offsets.insert(offset) {
                    return Err(WORKBOOK);
                }
            }
            0x00fc => {
                sst = Some(data);
                sst_bytes = data.len() as u64;
                continued = false;
            }
            0x003c if in_sst => {
                sst_bytes = sst_bytes.checked_add(data.len() as u64).ok_or(GRID_LIMIT)?;
                continued = true;
            }
            0x000a => break,
            _ => {}
        }
        in_sst = tag == 0x00fc || (tag == 0x003c && in_sst);
    }
    let mut offsets = offsets.into_iter().peekable();
    let mut available = cell_limit;
    let mut string_refs = 0u64;
    while let Some(start) = offsets.next() {
        let end = offsets.peek().copied().unwrap_or(workbook.len());
        let sheet = workbook.get(start..end).ok_or(WORKBOOK)?;
        available -= xls_sheet(sheet, available, &mut string_refs)?;
    }
    // The eager reader clones shared strings into the cells. Budget each
    // reference by the smaller of the stream size and the BIFF string limit
    // in UTF-8 before allowing the eager parser to open the workbook.
    let max_chars = sst
        .filter(|_| !continued)
        .and_then(single_record_sst_max)
        .unwrap_or(sst_bytes.min(u64::from(u16::MAX)));
    let max_shared_value = 4 * max_chars;
    grid(string_refs, max_shared_value, EXPANDED_VALUES)?;
    Ok(())
}

/// For an SST contained in one record, a UTF-16 character count bounds
/// the UTF-8 storage for each decoded string. Continued tables use a
/// conservative bound based on their combined record size.
fn single_record_sst_max(data: &[u8]) -> Option<u64> {
    let mut strings = data.get(8..)?;
    let mut max = 0;
    while !strings.is_empty() {
        let ([a, b, flags], rest) = strings.split_first_chunk::<3>()?;
        let chars = usize::from(u16::from_le_bytes([*a, *b]));
        strings = rest;
        let mut suffix = 0usize;
        if flags & 8 != 0 {
            let (count, rest) = strings.split_first_chunk::<2>()?;
            strings = rest;
            suffix = usize::from(u16::from_le_bytes(*count)) * 4;
        }
        if flags & 4 != 0 {
            let (length, rest) = strings.split_first_chunk::<4>()?;
            strings = rest;
            suffix = suffix.checked_add(u32::from_le_bytes(*length) as usize)?;
        }
        let encoded = chars * if flags & 1 != 0 { 2 } else { 1 };
        strings = strings.get(encoded.checked_add(suffix)?..)?;
        max = max.max(chars as u64);
    }
    Some(max)
}

fn record<'a>(stream: &mut &'a [u8]) -> Check<(u16, &'a [u8])> {
    let (header, rest) = stream.split_first_chunk::<4>().ok_or(WORKBOOK)?;
    let tag = u16::from_le_bytes([header[0], header[1]]);
    let size = u16::from_le_bytes([header[2], header[3]]) as usize;
    let (data, rest) = rest.split_at_checked(size).ok_or(WORKBOOK)?;
    *stream = rest;
    Ok((tag, data))
}

fn xls_sheet(mut stream: &[u8], limit: u64, string_refs: &mut u64) -> Check<u64> {
    let mut bounds = Bounds::default();
    let mut area = 0;
    let mut formula = (0, 0);
    let mut depth = 0u32;
    let mut started = false;
    while !stream.is_empty() {
        let (tag, data) = record(&mut stream)?;
        match tag {
            0x0809 if started => depth = depth.checked_add(1).ok_or(WORKBOOK)?,
            0x0809 => started = true,
            0x000a if depth != 0 => depth -= 1,
            _ if depth != 0 => {}
            0x000a => return Ok(area),
            0x0200 => {
                let data_length = data.len();
                let (first_row, end_row, first_column, end_column) = match data_length {
                    10 => (
                        u32::from(le_u16(data, 0)?),
                        u32::from(le_u16(data, 2)?),
                        4,
                        6,
                    ),
                    14 | 16 => {
                        let first =
                            u32::from_le_bytes(data[0..4].try_into().map_err(|_| WORKBOOK)?);
                        let end = u32::from_le_bytes(data[4..8].try_into().map_err(|_| WORKBOOK)?);
                        (first, end, 8, 10)
                    }
                    _ => return Err(WORKBOOK),
                };
                let first_column = u32::from(le_u16(data, first_column)?);
                let end_column = u32::from(le_u16(data, end_column)?);
                if end_row > first_row && end_column > first_column {
                    grid(
                        u64::from(end_row - first_row),
                        u64::from(end_column - first_column),
                        limit,
                    )?;
                }
            }
            0x0207 => area = bounds.add(formula, limit)?,
            0x0203 | 0x0204 | 0x00d6 | 0x0205 | 0x027e | 0x00fd | 0x00bd | 0x0006 => {
                let [r0, r1, c0, c1] = *data.first_chunk::<4>().ok_or(WORKBOOK)?;
                let row = u32::from(u16::from_le_bytes([r0, r1]));
                let col = u32::from(u16::from_le_bytes([c0, c1]));
                area = bounds.add((row, col), limit)?;
                if tag == 0x0006 {
                    formula = (row, col);
                } else if tag == 0x00fd {
                    *string_refs = string_refs.checked_add(1).ok_or(GRID_LIMIT)?;
                } else if tag == 0x00bd {
                    let end = u32::from(u16::from_le_bytes(*data.last_chunk().ok_or(WORKBOOK)?));
                    let width = end
                        .checked_sub(col)
                        .and_then(|n| n.checked_add(1))
                        .ok_or(COORDINATE)?;
                    if data.len() as u64 != 6 + 6 * u64::from(width) || width > u32::from(u16::MAX)
                    {
                        return Err(WORKBOOK);
                    }
                    area = bounds.add((row, end), limit)?;
                }
            }
            _ => {}
        }
    }
    Err(WORKBOOK)
}

fn le_u16(data: &[u8], start: usize) -> Check<u16> {
    let bytes = data
        .get(start..)
        .and_then(<[u8]>::first_chunk)
        .ok_or(WORKBOOK)?;
    Ok(u16::from_le_bytes(*bytes))
}

pub(crate) fn check_ods(bytes: &[u8]) -> Check<()> {
    let mut archive = archive(bytes)?;
    let content = archive.by_name("content.xml").map_err(|_| WORKBOOK)?;
    ods_dimensions(BufReader::new(content), CELL_LIMIT)
}

fn repeats(event: &BytesStart<'_>, key: &[u8]) -> Check<u64> {
    event
        .try_get_attribute(key)
        .map_err(|_| WORKBOOK)?
        .map_or(Ok(1), |attr| {
            let value = std::str::from_utf8(&attr.value).map_err(|_| WORKBOOK)?;
            value
                .parse::<u32>()
                .ok()
                .filter(|&n| n > 0)
                .map(u64::from)
                .ok_or(COORDINATE)
        })
}

#[derive(Default)]
struct OdsSheet {
    rows: u64,
    max_columns: u64,
    row: Option<OdsRow>,
}

struct OdsRow {
    start: u64,
    repeats: u64,
    columns: u64,
    max_repeat: u64,
}

fn ods_dimensions(content: impl BufRead, mut available: u64) -> Check<()> {
    let mut reader = quick_xml::Reader::from_reader(content);
    reader.config_mut().expand_empty_elements = true;
    let mut buffer = Vec::new();
    let mut sheet: Option<OdsSheet> = None;
    let mut bytes_available = EXPANDED_VALUES;
    loop {
        let before = reader.buffer_position();
        match reader.read_event_into(&mut buffer).map_err(|_| WORKBOOK)? {
            Event::Start(e) if e.name().as_ref() == b"table:table" => {
                if sheet.replace(OdsSheet::default()).is_some() {
                    return Err(WORKBOOK);
                }
            }
            Event::Start(e) if e.name().as_ref() == b"table:table-row" => {
                let sheet = sheet.as_mut().ok_or(WORKBOOK)?;
                let repeats = repeats(&e, b"table:number-rows-repeated")?;
                if sheet
                    .row
                    .replace(OdsRow {
                        start: before,
                        repeats,
                        columns: 0,
                        max_repeat: 1,
                    })
                    .is_some()
                {
                    return Err(WORKBOOK);
                }
            }
            Event::Start(e)
                if matches!(
                    e.name().as_ref(),
                    b"table:table-cell" | b"table:covered-table-cell"
                ) =>
            {
                let row = sheet
                    .as_mut()
                    .and_then(|s| s.row.as_mut())
                    .ok_or(WORKBOOK)?;
                let repeats = repeats(&e, b"table:number-columns-repeated")?;
                row.columns = row
                    .columns
                    .checked_add(repeats)
                    .filter(|&c| c <= CELL_LIMIT)
                    .ok_or(GRID_LIMIT)?;
                row.max_repeat = row.max_repeat.max(repeats);
            }
            Event::End(e) if e.name().as_ref() == b"table:table-row" => {
                let sheet = sheet.as_mut().ok_or(WORKBOOK)?;
                let row = sheet.row.take().ok_or(WORKBOOK)?;
                sheet.rows = sheet
                    .rows
                    .checked_add(row.repeats)
                    .filter(|&r| r <= CELL_LIMIT)
                    .ok_or(GRID_LIMIT)?;
                sheet.max_columns = sheet.max_columns.max(row.columns);
                grid(sheet.rows, sheet.max_columns, available)?;
                let copies = grid(row.repeats, row.max_repeat, CELL_LIMIT)?;
                bytes_available -= grid(
                    reader.buffer_position() - row.start,
                    copies,
                    bytes_available,
                )?;
            }
            Event::End(e) if e.name().as_ref() == b"table:table" => {
                let sheet = sheet.take().ok_or(WORKBOOK)?;
                available -= grid(sheet.rows, sheet.max_columns, available)?;
            }
            Event::DocType(_) => return Err(WORKBOOK),
            Event::Eof if sheet.is_none() => return Ok(()),
            Event::Eof => return Err(WORKBOOK),
            _ => {}
        }
        buffer.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_based_coordinates_reject_overflow() {
        assert_eq!(one_based((0, u32::MAX)), Err(COORDINATE));
        assert_eq!(one_based((u32::MAX, 0)), Err(COORDINATE));
        assert_eq!(one_based((1, 2)), Ok((2, 3)));
    }

    #[test]
    fn ods_repeat_dimensions_are_charged_before_decoding() {
        let content = br#"<table:table><table:table-row table:number-rows-repeated="3"><table:table-cell table:number-columns-repeated="2"/></table:table-row></table:table>"#;
        assert_eq!(ods_dimensions(content.as_slice(), 5), Err(GRID_LIMIT));
        assert_eq!(ods_dimensions(content.as_slice(), 6), Ok(()));
    }
}

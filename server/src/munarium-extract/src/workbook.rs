// SPDX-License-Identifier: Apache-2.0
//! Validate workbook dimensions and expansion costs before emitting cells.
use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, BufReader, Cursor, Read};

use quick_xml::events::{BytesStart, Event};

mod biff;
pub(crate) mod ods;
mod xls;

pub(crate) const CELL_LIMIT: u64 = munarium_limits::Limit::WorkbookCells.max();
const XLS_BYTES: u64 = munarium_limits::Limit::XlsBytes.max();
const ARCHIVE_BYTES: u64 = munarium_limits::Limit::WorkbookArchive.max();
const EXPANDED_VALUES: u64 = 64 * 1024 * 1024;
const CONTINUE_LIMIT: usize = 4096;

pub(crate) const GRID_LIMIT: Issue = Issue::Gap("spreadsheet_grid_limit");
pub(crate) const COORDINATE: Issue = Issue::Gap("spreadsheet_invalid_coordinate");
pub(crate) const WORKBOOK: Issue = Issue::Gap("spreadsheet_unreadable");
pub(crate) const FORMULA: Issue = Issue::Gap("spreadsheet_formula_unavailable");
pub(crate) const CACHE: Issue = Issue::Gap("spreadsheet_formula_cache_missing");

use munarium_limits::Limit;

/// Keep the existing public gap code separate from a measurable refusal.
/// Other parser safeguards also use GRID_LIMIT and have no cell count.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Issue {
    Gap(&'static str),
    Exceeded(Limit, u64),
}

impl Issue {
    pub(crate) const fn code(self) -> &'static str {
        match self {
            Self::Gap(code) => code,
            Self::Exceeded(..) => GRID_LIMIT.code(),
        }
    }
}

pub(crate) type Check<T> = std::result::Result<T, Issue>;

fn cells(rows: u64, columns: u64, available: u64) -> Check<u64> {
    let area = rows.checked_mul(columns).ok_or(GRID_LIMIT)?;
    if area <= available {
        Ok(area)
    } else if area > CELL_LIMIT {
        Err(Issue::Exceeded(Limit::WorkbookCells, area))
    } else {
        Err(GRID_LIMIT)
    }
}

pub(crate) fn spend_cells(remaining: &mut u64, limit: u64, used: u64) -> Check<()> {
    *remaining = remaining.checked_sub(used).ok_or_else(|| {
        if limit == CELL_LIMIT {
            Issue::Exceeded(Limit::WorkbookCells, limit - *remaining + used)
        } else {
            GRID_LIMIT
        }
    })?;
    Ok(())
}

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
        self.area(limit)
    }

    pub(crate) fn area(&self, limit: u64) -> Check<u64> {
        let Some((min, max)) = self.0 else {
            return Ok(0);
        };
        cells(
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

fn archive(bytes: &[u8]) -> Check<zip::ZipArchive<Cursor<&[u8]>>> {
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes)).map_err(|_| WORKBOOK)?;
    let mut size = 0u64;
    for index in 0..archive.len() {
        let entry = archive.by_index_raw(index).map_err(|_| WORKBOOK)?;
        size = size.checked_add(entry.size()).ok_or(GRID_LIMIT)?;
        if size > ARCHIVE_BYTES {
            return Err(Issue::Exceeded(Limit::WorkbookArchive, size));
        }
    }
    Ok(archive)
}

pub(crate) fn check_xlsx(
    bytes: &[u8],
    cell_limit: u64,
) -> Check<BTreeMap<String, Vec<ArrayRange>>> {
    let mut archive = archive(bytes)?;
    let mut target = None;
    let mut in_relationships = false;
    scan_xlsx_part(
        &mut archive,
        "_rels/.rels",
        Some(b"Relationships"),
        |element| {
            match element.local_name().as_ref() {
                b"Relationships" => in_relationships = true,
                b"Relationship" if in_relationships => {
                    let office_document = element
                        .try_get_attribute("Type")
                        .map_err(|_| WORKBOOK)?
                        .is_some_and(|attr| attr.value.ends_with(b"/relationships/officeDocument"));
                    if !office_document {
                        return Ok(());
                    }
                    if let Some(attr) = element.try_get_attribute("Target").map_err(|_| WORKBOOK)? {
                        let raw = std::str::from_utf8(&attr.value).map_err(|_| WORKBOOK)?;
                        target = Some(
                            quick_xml::escape::unescape(raw)
                                .map_err(|_| WORKBOOK)?
                                .into_owned(),
                        );
                    }
                }
                _ => {}
            }
            Ok(())
        },
    )?;
    let target = target.ok_or(WORKBOOK)?;
    // Calamine uses the package target's folder even when the workbook and
    // its relationships are relocated away from xl/workbook.xml.
    let (folder, name) = target
        .rsplit_once('/')
        .map_or(("", target.as_str()), |(dir, name)| {
            (&target[..dir.len() + 1], name)
        });
    let folder = folder.strip_prefix('/').unwrap_or(folder);
    let name = if name.is_empty() {
        "workbook.xml"
    } else {
        name
    };

    let mut longest_target = 0;
    let mut relationships = BTreeMap::new();
    scan_xlsx_part(
        &mut archive,
        &format!("{folder}_rels/{name}.rels"),
        Some(b"Relationships"),
        |e| {
            if e.local_name().as_ref() == b"Relationship" {
                if let (Some(id), Some(target)) = (attribute(e, "Id")?, attribute(e, "Target")?) {
                    longest_target = longest_target.max(target.len() as u64);
                    relationships.insert(id, target);
                }
            }
            Ok(())
        },
    )?;
    let mut sheets = BTreeMap::new();
    let mut metadata_left = EXPANDED_VALUES;
    scan_xlsx_part(
        &mut archive,
        &format!("{folder}{name}"),
        Some(b"workbook"),
        |e| {
            if e.local_name().as_ref() == b"sheet" {
                if sheets.len() == 4096 {
                    return Err(GRID_LIMIT);
                }
                // Each sheet copies the target and folder prefix before the
                // eager reader sees them. Debit that copy before creating it.
                metadata_left = metadata_left
                    .checked_sub(128 + folder.len() as u64 + longest_target)
                    .ok_or(GRID_LIMIT)?;
                let name = attribute(e, "name")?.ok_or(WORKBOOK)?;
                let name = quick_xml::escape::unescape(&name)
                    .map_err(|_| WORKBOOK)?
                    .into_owned();
                let mut id = None;
                for attr in e.attributes() {
                    let attr = attr.map_err(|_| WORKBOOK)?;
                    if attr.key.local_name().as_ref() == b"id" {
                        id = Some(attr.value.into_owned());
                    }
                }
                let id = id
                    .and_then(|id| String::from_utf8(id).ok())
                    .ok_or(WORKBOOK)?;
                let target = relationships.get(&id).ok_or(WORKBOOK)?;
                let path = match target.strip_prefix('/') {
                    Some(absolute) => absolute.to_owned(),
                    None => format!("{folder}{target}"),
                };
                let name = if name.is_empty() {
                    return Err(WORKBOOK);
                } else {
                    name
                };
                if sheets.insert(name, path).is_some() {
                    return Err(WORKBOOK);
                }
            }
            Ok(())
        },
    )?;
    let mut styles = XlsxStyles::default();
    scan_xlsx_part(&mut archive, &format!("{folder}styles.xml"), None, |e| {
        styles.add(e)
    })?;
    styles.check(metadata_left)?;
    let entries: BTreeMap<_, _> = archive
        .file_names_raw()
        .enumerate()
        .map(|(index, name)| (normalized_part(name), index))
        .collect();
    let mut budget = XlsxBudget::new(cell_limit, ARCHIVE_BYTES * 3);
    let mut arrays = BTreeMap::new();
    for (name, path) in sheets {
        let Some(&index) = entries.get(&normalized_part(path.as_bytes())) else {
            continue;
        };
        let size = archive.by_index_raw(index).map_err(|_| WORKBOOK)?.size();
        budget.register_sheet(index, size)?;
        let mut ranges = Vec::new();
        scan_xlsx_entry(&mut archive, index, Some(b"sheetData"), |e| {
            match e.local_name().as_ref() {
                b"c" => budget.cell()?,
                b"f" if attribute(e, "t")?.as_deref() == Some("array") => {
                    if let Some(reference) = attribute(e, "ref")? {
                        if ranges.len() == 64 {
                            return Err(GRID_LIMIT);
                        }
                        ranges.push(ArrayRange::parse(&reference)?);
                    }
                }
                _ => {}
            }
            Ok(())
        })?;
        arrays.insert(name, ranges);
    }
    Ok(arrays)
}

fn scan_xlsx_part(
    archive: &mut zip::ZipArchive<Cursor<&[u8]>>,
    path: &str,
    end_at: Option<&[u8]>,
    visit: impl FnMut(&BytesStart<'_>) -> Check<()>,
) -> Check<()> {
    // The pinned reader uses the last matching raw name, with either slash
    // and ASCII case folded. Account for that same entry before it opens it.
    let key = normalized_part(path.as_bytes());
    let index = archive
        .file_names_raw()
        .enumerate()
        .fold(None, |found, (i, name)| {
            if normalized_part(name) == key {
                Some(i)
            } else {
                found
            }
        });
    let Some(index) = index else { return Ok(()) };
    scan_xlsx_entry(archive, index, end_at, visit)
}

fn normalized_part(path: &[u8]) -> Vec<u8> {
    path.iter()
        .map(|&byte| {
            if byte == b'\\' {
                b'/'
            } else {
                byte.to_ascii_lowercase()
            }
        })
        .collect()
}

fn scan_xlsx_entry(
    archive: &mut zip::ZipArchive<Cursor<&[u8]>>,
    index: usize,
    end_at: Option<&[u8]>,
    mut visit: impl FnMut(&BytesStart<'_>) -> Check<()>,
) -> Check<()> {
    let options = zip::read::ZipReadOptions::new().enforce_header_consistency(true);
    let file = archive
        .by_index_with_options(index, options)
        .map_err(|_| WORKBOOK)?;
    let mut reader = quick_xml::Reader::from_reader(BufReader::new(file));
    let mut buffer = Vec::new();
    loop {
        match reader.read_event_into(&mut buffer).map_err(|_| WORKBOOK)? {
            Event::Start(ref e) | Event::Empty(ref e) => {
                // Reject duplicate attributes before sizing values. The
                // dependency's multi-attribute lookups can stop at a later
                // duplicate than a single-attribute lookup would.
                for (index, attribute) in e.attributes().enumerate() {
                    if index == 256 {
                        return Err(GRID_LIMIT);
                    }
                    attribute.map_err(|_| WORKBOOK)?;
                }
                visit(e)?;
            }
            Event::End(e) if end_at == Some(e.local_name().as_ref()) => return Ok(()),
            Event::DocType(_) => return Err(WORKBOOK),
            Event::Eof => return Ok(()),
            _ => {}
        }
        buffer.clear();
    }
}

fn attribute(element: &BytesStart<'_>, key: &str) -> Check<Option<String>> {
    element
        .try_get_attribute(key)
        .map_err(|_| WORKBOOK)?
        .map(|attr| String::from_utf8(attr.value.into_owned()).map_err(|_| WORKBOOK))
        .transpose()
}

struct XlsxBudget {
    cells_seen: u64,
    cell_limit: u64,
    xml_bytes: u64,
    targets: BTreeSet<usize>,
}

impl XlsxBudget {
    fn new(cells: u64, xml_bytes: u64) -> Self {
        Self {
            cells_seen: 0,
            cell_limit: cells,
            xml_bytes,
            targets: BTreeSet::new(),
        }
    }

    fn register_sheet(&mut self, index: usize, size: u64) -> Check<()> {
        if !self.targets.insert(index) {
            return Err(GRID_LIMIT);
        }
        // Reserve preflight, streaming and one possible value-only retry.
        self.xml_bytes -= grid(3, size, self.xml_bytes)?;
        Ok(())
    }

    fn cell(&mut self) -> Check<()> {
        // Stop at the first excess cell. Later records have not been read.
        self.cells_seen = self.cells_seen.checked_add(1).ok_or(GRID_LIMIT)?;
        if self.cells_seen > self.cell_limit {
            return Err(if self.cell_limit == CELL_LIMIT {
                Issue::Exceeded(Limit::WorkbookCells, self.cells_seen)
            } else {
                GRID_LIMIT
            });
        }
        Ok(())
    }
}

pub(crate) struct ArrayRange {
    start: Position,
    end: Position,
}

impl ArrayRange {
    fn parse(address: &str) -> Check<Self> {
        fn position(address: &str) -> Check<Position> {
            let split = address
                .bytes()
                .position(|byte| !byte.is_ascii_alphabetic())
                .ok_or(COORDINATE)?;
            let column = address[..split]
                .bytes()
                .try_fold(0u32, |column, byte| {
                    column
                        .checked_mul(26)?
                        .checked_add(u32::from(byte.to_ascii_uppercase() - b'A' + 1))
                })
                .ok_or(COORDINATE)?;
            let row = address[split..].parse::<u32>().map_err(|_| COORDINATE)?;
            if !(1..=1_048_576).contains(&row) || !(1..=16_384).contains(&column) {
                return Err(COORDINATE);
            }
            Ok((row - 1, column - 1))
        }
        let (first, last) = address.split_once(':').unwrap_or((address, address));
        let (start, end) = (position(first)?, position(last)?);
        if end.0 < start.0 || end.1 < start.1 {
            return Err(COORDINATE);
        }
        Ok(Self { start, end })
    }

    pub(crate) fn contains(&self, (row, column): Position) -> bool {
        (self.start.0..=self.end.0).contains(&row) && (self.start.1..=self.end.1).contains(&column)
    }
}

fn attribute_bytes(element: &BytesStart<'_>, key: &str) -> Check<u64> {
    Ok(element
        .try_get_attribute(key)
        .map_err(|_| WORKBOOK)?
        .map_or(0, |attr| attr.value.len() as u64))
}

#[derive(Default)]
struct XlsxStyles {
    longest_font: u64,
    longest_format: u64,
    styles: u64,
}

impl XlsxStyles {
    fn add(&mut self, element: &BytesStart<'_>) -> Check<()> {
        match element.local_name().as_ref() {
            b"name" => self.longest_font = self.longest_font.max(attribute_bytes(element, "val")?),
            b"numFmt" => {
                self.longest_format = self
                    .longest_format
                    .max(attribute_bytes(element, "formatCode")?)
            }
            b"xf" => self.styles += 1,
            _ => {}
        }
        Ok(())
    }

    fn check(&self, available: u64) -> Check<()> {
        // Eager style construction clones the font name and number format
        // into the XF; colors, borders and fills are fixed-size values.
        grid(
            self.styles,
            384 + self.longest_font + self.longest_format,
            available,
        )?;
        Ok(())
    }
}

pub(crate) fn read_xls(bytes: &[u8], cell_limit: u64) -> Check<crate::located::Table> {
    if bytes.len() as u64 > XLS_BYTES {
        return Err(Issue::Exceeded(Limit::XlsBytes, bytes.len() as u64));
    }
    let mut file = cfb::CompoundFile::open(Cursor::new(bytes)).map_err(|_| WORKBOOK)?;
    let name = if file.is_stream("/Workbook") {
        "/Workbook"
    } else {
        "/Book"
    };
    let stream = file.open_stream(name).map_err(|_| WORKBOOK)?;
    if stream.len() > XLS_BYTES {
        return Err(Issue::Exceeded(Limit::XlsBytes, stream.len()));
    }
    let mut workbook = Vec::new();
    stream
        .take(XLS_BYTES + 1)
        .read_to_end(&mut workbook)
        .map_err(|_| WORKBOOK)?;
    if workbook.len() as u64 > XLS_BYTES {
        return Err(Issue::Exceeded(Limit::XlsBytes, workbook.len() as u64));
    }

    // Sheet offsets can be out of tab order. Use the sorted offsets to
    // bound each stream, then emit the sheets in workbook order.
    let mut sheet_names = Vec::new();
    let mut strings = Vec::new();
    let mut codepage = 1252;
    let mut remaining = workbook.as_slice();
    let mut offsets = BTreeSet::new();
    let mut max_chars = 0;
    let mut old_biff = false;
    let mut continued = 0;
    let mut max_sheet_name = 0;
    let mut max_defined_name = 0;
    let mut defined_names = 0;
    while !remaining.is_empty() {
        let (tag, data) = record(&mut remaining)?;
        check_continue(tag, data, &mut continued, CONTINUE_LIMIT)?;
        match tag {
            0x0809 => {
                let version = le_u16(data, 0)?;
                old_biff = matches!(version, 0x0002 | 0x0007 | 0x0200 | 0x0300 | 0x0400 | 0x0500)
                    || (version == 0 && le_u16(data, 2).ok() == Some(0x1000));
            }
            0x0042 => codepage = le_u16(data, 0)?,
            0x0085 => {
                let offset =
                    u32::from_le_bytes(data.first_chunk().copied().ok_or(WORKBOOK)?) as usize;
                if !offsets.insert(offset) {
                    return Err(WORKBOOK);
                }
                sheet_names.push((offset, data.get(6..).ok_or(WORKBOOK)?));
                max_sheet_name = max_sheet_name.max(u64::from(*data.get(6).ok_or(WORKBOOK)?));
            }
            0x0018 => {
                max_defined_name = max_defined_name.max(u64::from(*data.get(3).ok_or(WORKBOOK)?));
                defined_names += 1;
            }
            0x00fc => {
                let mut parts = Vec::new();
                while remaining.starts_with(&[0x3c, 0]) {
                    let (tag, continuation) = record(&mut remaining)?;
                    check_continue(tag, continuation, &mut continued, CONTINUE_LIMIT)?;
                    parts.push(continuation);
                }
                strings.clear();
                max_chars = biff::shared_strings(data, &parts, &mut strings)?;
            }
            0x000a => break,
            _ => {}
        }
    }
    // Budget each reference by the largest validated string's UTF-8 bound.
    let max_shared_value = 4 * max_chars;
    // Defined names can each copy a sheet name into their address. Formula
    // tokens can copy a defined name or a quoted sheet name into the result.
    let mut bytes_available = EXPANDED_VALUES;
    bytes_available -= grid(defined_names, 4 * max_sheet_name, bytes_available)?;
    let max_identifier_bytes = (8 * max_sheet_name + 2).max(4 * max_defined_name);
    let mut offsets = offsets.into_iter().peekable();
    let mut sheets = BTreeMap::new();
    let mut available = cell_limit;
    let mut records_left = cell_limit;
    while let Some(start) = offsets.next() {
        let end = offsets.peek().copied().unwrap_or(workbook.len());
        let sheet = workbook.get(start..end).ok_or(WORKBOOK)?;
        let costs = xls_sheet(sheet, cell_limit, &mut records_left, old_biff)?;
        sheets.insert(start, (sheet, costs.unordered));
        spend_cells(&mut available, cell_limit, costs.area)?;
        bytes_available -=
            costs.expansion(max_shared_value, max_identifier_bytes, bytes_available)?;
    }
    let mut table = crate::located::Table::default();
    let decoder = xls::Decoder::new(old_biff, codepage, &strings)?;
    for (start, name) in sheet_names {
        let &(sheet, unordered) = sheets.get(&start).ok_or(WORKBOOK)?;
        decoder.sheet(&mut table, name, sheet, unordered)?;
    }
    Ok(table)
}

fn check_continue(tag: u16, data: &[u8], count: &mut usize, limit: usize) -> Check<()> {
    if tag != 0x003c {
        *count = 0;
    } else {
        if data.is_empty() {
            return Err(WORKBOOK);
        }
        *count = count
            .checked_add(1)
            .filter(|&n| n <= limit)
            .ok_or(GRID_LIMIT)?;
    }
    Ok(())
}

fn record<'a>(stream: &mut &'a [u8]) -> Check<(u16, &'a [u8])> {
    let (header, rest) = stream.split_first_chunk::<4>().ok_or(WORKBOOK)?;
    let tag = u16::from_le_bytes([header[0], header[1]]);
    let size = u16::from_le_bytes([header[2], header[3]]) as usize;
    let (data, rest) = rest.split_at_checked(size).ok_or(WORKBOOK)?;
    *stream = rest;
    Ok((tag, data))
}

#[derive(Default)]
struct XlsSheet {
    unordered: bool,
    area: u64,
    string_refs: u64,
    shared_formula_refs: u64,
    largest_shared_formula: u64,
    inline_formula_bytes: u64,
    formula_index_entries: u64,
    wide_formulas: u64,
}

impl XlsSheet {
    fn expansion(&self, shared_string: u64, identifier: u64, mut available: u64) -> Check<u64> {
        let budget = available;
        grid(self.wide_formulas, self.shared_formula_refs, CELL_LIMIT)?;
        available -= grid(self.string_refs, shared_string, available)?;
        // Calamine indexes each narrow shared range once per covered column.
        // Allow 32 bytes per stored tuple, including capacity headroom.
        available -= grid(self.formula_index_entries, 32, available)?;
        let shared_bytes = grid(
            self.shared_formula_refs,
            self.largest_shared_formula,
            available,
        )?;
        let bytes = self
            .inline_formula_bytes
            .checked_add(shared_bytes)
            .ok_or(GRID_LIMIT)?;
        // Tokens expand to operators, literals, A1 references and function
        // names. Name lookups use at least five encoded bytes per token.
        available -= grid(bytes, 64, available)?;
        available -= grid(bytes / 5, identifier, available)?;
        Ok(budget - available)
    }
}

fn xls_sheet(
    mut stream: &[u8],
    limit: u64,
    records_left: &mut u64,
    old_biff: bool,
) -> Check<XlsSheet> {
    let mut bounds = Bounds::default();
    let mut costs = XlsSheet::default();
    let mut formula = (0, 0);
    let mut previous_row = 0;
    let mut depth = 0u32;
    let mut started = false;
    let mut continued = 0;
    while !stream.is_empty() {
        let (tag, data) = record(&mut stream)?;
        check_continue(tag, data, &mut continued, CONTINUE_LIMIT)?;
        match tag {
            0x0809 if started => depth = depth.checked_add(1).ok_or(WORKBOOK)?,
            0x0809 => started = true,
            0x000a if depth != 0 => depth -= 1,
            _ if depth != 0 => {}
            0x000a => return Ok(costs),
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
                    costs.area = costs.area.max(cells(
                        u64::from(end_row - first_row),
                        u64::from(end_column - first_column),
                        limit,
                    )?);
                }
            }
            0x00e5 => {
                // Merges store one rectangle per complete tuple, not cells.
                let count = usize::from(le_u16(data, 0)?);
                if 2 + count * 8 > data.len() {
                    return Err(WORKBOOK);
                }
            }
            0x04bc | 0x0221 => {
                let offset = if tag == 0x04bc { 8 } else { 12 };
                if data.len() > offset {
                    let tokens = &data[offset..];
                    biff::formula(tokens, old_biff)?;
                    costs.largest_shared_formula =
                        costs.largest_shared_formula.max(tokens.len() as u64);
                    let width = u64::from(data[5].saturating_sub(data[4])) + 1;
                    // Ranges wider than 64 columns stay in a single-entry list.
                    let entries = if width <= 64 { width } else { 1 };
                    costs.wide_formulas += u64::from(width > 64);
                    costs.formula_index_entries += entries;
                }
            }
            0x0207 => {
                biff::string(data, old_biff)?;
                spend_cells(records_left, limit, 1)?;
                costs.area = costs.area.max(bounds.add(formula, limit)?);
            }
            0x0203 | 0x0204 | 0x00d6 | 0x0205 | 0x027e | 0x00fd | 0x00bd | 0x0006 => {
                spend_cells(records_left, limit, 1)?;
                let [r0, r1, c0, c1] = *data.first_chunk::<4>().ok_or(WORKBOOK)?;
                let row = u32::from(u16::from_le_bytes([r0, r1]));
                costs.unordered |= row < previous_row;
                previous_row = row;
                let col = u32::from(u16::from_le_bytes([c0, c1]));
                costs.area = costs.area.max(bounds.add((row, col), limit)?);
                if tag == 0x0006 {
                    formula = (row, col);
                    let tokens = data.get(20..).ok_or(WORKBOOK)?;
                    if biff::formula(tokens, old_biff)? {
                        costs.shared_formula_refs += 1;
                    } else {
                        costs.inline_formula_bytes += tokens.len() as u64;
                    }
                } else if tag == 0x00fd {
                    costs.string_refs += 1;
                } else if matches!(tag, 0x0204 | 0x00d6) {
                    biff::string(data.get(6..).ok_or(WORKBOOK)?, old_biff)?;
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
                    spend_cells(records_left, limit, u64::from(width - 1))?;
                    costs.area = costs.area.max(bounds.add((row, end), limit)?);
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
    ods_dimensions(BufReader::new(content), CELL_LIMIT, EXPANDED_VALUES)
}

fn repeats(event: &BytesStart<'_>, key: &[u8]) -> Check<u64> {
    event
        .try_get_attribute(key)
        .map_err(|_| WORKBOOK)?
        .map_or(Ok(1), |attr| {
            let raw = std::str::from_utf8(&attr.value).map_err(|_| WORKBOOK)?;
            let value = quick_xml::escape::unescape(raw).map_err(|_| WORKBOOK)?;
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
    spaces: u64,
}

fn ods_dimensions(
    content: impl BufRead,
    mut available: u64,
    mut bytes_available: u64,
) -> Check<()> {
    let cell_limit = available;
    let mut reader = quick_xml::Reader::from_reader(content);
    reader.config_mut().expand_empty_elements = true;
    let mut buffer = Vec::new();
    let mut sheet: Option<OdsSheet> = None;
    let mut style_name_bytes = 0;
    loop {
        let before = reader.buffer_position();
        match reader.read_event_into(&mut buffer).map_err(|_| WORKBOOK)? {
            Event::Start(e) if e.name().as_ref() == b"style:style" => {
                style_name_bytes = attribute_bytes(&e, "style:name")?;
            }
            Event::Start(e) if e.name().as_ref() == b"style:table-properties" => {
                bytes_available = bytes_available
                    .checked_sub(style_name_bytes)
                    .ok_or(GRID_LIMIT)?;
            }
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
                        spaces: 0,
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
                row.columns = row.columns.checked_add(repeats).ok_or(GRID_LIMIT)?;
                cells(1, row.columns, CELL_LIMIT)?;
                row.max_repeat = row.max_repeat.max(repeats);
            }
            Event::Start(e) if e.name().as_ref() == b"text:s" => {
                if let Some(row) = sheet.as_mut().and_then(|sheet| sheet.row.as_mut()) {
                    row.spaces = row
                        .spaces
                        .checked_add(repeats(&e, b"text:c")?)
                        .filter(|&spaces| spaces <= bytes_available)
                        .ok_or(GRID_LIMIT)?;
                }
            }
            Event::End(e) if e.name().as_ref() == b"table:table-row" => {
                let sheet = sheet.as_mut().ok_or(WORKBOOK)?;
                let row = sheet.row.take().ok_or(WORKBOOK)?;
                sheet.rows = sheet.rows.checked_add(row.repeats).ok_or(GRID_LIMIT)?;
                cells(sheet.rows, 1, CELL_LIMIT)?;
                sheet.max_columns = sheet.max_columns.max(row.columns);
                cells(sheet.rows, sheet.max_columns, cell_limit)?;
                // Row markup is consumed once. Only explicit text-space
                // runs expand during parsing. Table::cell meters emitted text.
                if row.spaces == 0 {
                    buffer.clear();
                    continue;
                }
                let copies = cells(row.repeats, row.max_repeat, CELL_LIMIT)?;
                let row_bytes = (reader.buffer_position() - row.start)
                    .checked_add(row.spaces)
                    .ok_or(GRID_LIMIT)?;
                bytes_available -= grid(row_bytes, copies, bytes_available)?;
            }
            Event::End(e) if e.name().as_ref() == b"table:table" => {
                let sheet = sheet.take().ok_or(WORKBOOK)?;
                spend_cells(
                    &mut available,
                    cell_limit,
                    cells(sheet.rows, sheet.max_columns, cell_limit)?,
                )?;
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

    fn append(stream: &mut Vec<u8>, tag: u16, data: &[u8]) {
        stream.extend(tag.to_le_bytes());
        stream.extend(u16::try_from(data.len()).unwrap().to_le_bytes());
        stream.extend(data);
    }

    #[test]
    fn xls_rejects_truncated_strings_in_all_cell_record_forms() {
        for tag in [0x0207, 0x0204, 0x00d6] {
            let mut stream = Vec::new();
            let mut cell = vec![0; if tag == 0x0207 { 0 } else { 6 }];
            cell.extend([2, 0, 0, b'A']);
            append(&mut stream, tag, &cell);
            append(&mut stream, 0x000a, &[]);
            assert!(matches!(
                xls_sheet(&stream, 1, &mut 1, false),
                Err(WORKBOOK)
            ));
        }
    }

    #[test]
    fn xls_duplicate_coordinates_still_spend_the_record_budget() {
        let mut stream = Vec::new();
        append(&mut stream, 0x0203, &[0; 14]);
        append(&mut stream, 0x0203, &[0; 14]);
        append(&mut stream, 0x000a, &[]);
        assert!(matches!(
            xls_sheet(&stream, 1, &mut 1, false),
            Err(GRID_LIMIT)
        ));
        let costs = xls_sheet(&stream, 1, &mut 2, false).unwrap();
        assert_eq!(costs.area, 1);
    }

    #[test]
    fn biff_continuations_and_wide_formula_lookups_have_work_caps() {
        let mut count = 0;
        assert_eq!(check_continue(0x003c, &[1], &mut count, 1), Ok(()));
        assert_eq!(check_continue(0x003c, &[1], &mut count, 1), Err(GRID_LIMIT));
        assert_eq!(check_continue(0x003c, &[], &mut count, 2), Err(WORKBOOK));
        let costs = XlsSheet {
            wide_formulas: 10001,
            shared_formula_refs: 1000,
            ..XlsSheet::default()
        };
        assert_eq!(costs.expansion(0, 0, EXPANDED_VALUES), Err(GRID_LIMIT));
    }

    #[test]
    fn xlsx_counts_until_the_first_excess_cell() {
        let mut budget = XlsxBudget::new(CELL_LIMIT, ARCHIVE_BYTES);
        for _ in 0..10_000_000 {
            budget.cell().unwrap();
        }
        assert_eq!(budget.cells_seen, 10_000_000);
        assert_eq!(
            budget.cell(),
            Err(Issue::Exceeded(Limit::WorkbookCells, 10_000_001))
        );
        assert_eq!(budget.cells_seen, 10_000_001);
    }

    #[test]
    fn xlsx_sheet_bytes_are_reserved_for_every_read() {
        let mut budget = XlsxBudget::new(2, 8);
        assert_eq!(budget.register_sheet(0, 2), Ok(()));
        assert_eq!(budget.register_sheet(1, 1), Err(GRID_LIMIT));
    }

    #[test]
    fn ods_charges_styles_again_after_closing_the_style_element() {
        let content = br#"<styles><style:style style:name="Harbor"><style:table-properties/></style:style><style:table-properties/></styles>"#;
        assert_eq!(ods_dimensions(content.as_slice(), 0, 11), Err(GRID_LIMIT));
        assert_eq!(ods_dimensions(content.as_slice(), 0, 12), Ok(()));
    }

    #[test]
    fn one_based_coordinates_reject_overflow() {
        assert_eq!(one_based((0, u32::MAX)), Err(COORDINATE));
        assert_eq!(one_based((u32::MAX, 0)), Err(COORDINATE));
        assert_eq!(one_based((1, 2)), Ok((2, 3)));
    }

    #[test]
    fn ods_repeat_dimensions_are_charged_before_decoding() {
        let content = br#"<table:table><table:table-row table:number-rows-repeated="3"><table:table-cell table:number-columns-repeated="2"/></table:table-row></table:table>"#;
        assert_eq!(
            ods_dimensions(content.as_slice(), 5, EXPANDED_VALUES),
            Err(GRID_LIMIT)
        );
        assert_eq!(
            ods_dimensions(content.as_slice(), 6, EXPANDED_VALUES),
            Ok(())
        );
    }

    #[test]
    fn ods_space_expansion_is_charged_before_decoding() {
        // The stored string makes the nested text inert to the eager reader.
        // Exercise the conservative preflight directly, without opening an ODS.
        let content = br#"<office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0"
            xmlns:table="urn:oasis:names:tc:opendocument:xmlns:table:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0">
          <office:body><office:spreadsheet><table:table table:name="Harbor"><table:table-row>
            <table:table-cell office:value-type="string" office:string-value="Harbor"><text:p><text:s text:c="1000000000"/></text:p></table:table-cell>
          </table:table-row></table:table></office:spreadsheet></office:body></office:document-content>"#;
        assert!(content.len() < 600);
        assert_eq!(
            ods_dimensions(content.as_slice(), 1, EXPANDED_VALUES),
            Err(GRID_LIMIT)
        );
    }

    #[test]
    fn ods_space_bytes_include_defaults_and_both_repeat_axes() {
        let row = r#"<table:table-row table:number-rows-repeated="2"><table:table-cell table:number-columns-repeated="3"><text:s/><text:s text:c="2"/></table:table-cell></table:table-row>"#;
        let content = format!("<table:table>{row}</table:table>");
        let expected = (row.len() as u64 + 3) * 6;
        assert_eq!(
            ods_dimensions(content.as_bytes(), 6, expected - 1),
            Err(GRID_LIMIT)
        );
        assert_eq!(ods_dimensions(content.as_bytes(), 6, expected), Ok(()));
    }

    #[test]
    fn xls_shared_and_array_formulas_are_charged_per_referencing_cell() {
        for (tag, header_bytes) in [(0x04bc, 8), (0x0221, 12)] {
            let mut stream = Vec::new();
            for row in 0u8..3 {
                let mut formula = [0; 27];
                formula[0] = row;
                formula[20] = 5;
                formula[22] = 1;
                append(&mut stream, 0x0006, &formula);
            }
            let mut shared = vec![0; header_bytes];
            shared[2] = 2;
            shared.extend([3, 0, 0x1e, 1, 0]);
            append(&mut stream, tag, &shared);
            append(&mut stream, 0x000a, &[]);

            let costs = xls_sheet(&stream, 3, &mut 3, false).unwrap();
            let expected = 32 + 3 * 5 * 64;
            assert_eq!(costs.expansion(0, 0, expected - 1), Err(GRID_LIMIT));
            assert_eq!(costs.expansion(0, 0, expected), Ok(expected));
        }
    }

    #[test]
    fn xlsx_styles_charge_variable_length_fields_per_style() {
        let mut costs = XlsxStyles::default();
        costs
            .add(&BytesStart::from_content("name val=\"Harbor\"", 4))
            .unwrap();
        costs
            .add(&BytesStart::from_content("numFmt formatCode=\"0.00\"", 6))
            .unwrap();
        for _ in 0..2 {
            costs.add(&BytesStart::new("xf")).unwrap();
        }
        let expected = (384 + 6 + 4) * 2;
        assert_eq!(costs.check(expected - 1), Err(GRID_LIMIT));
        assert_eq!(costs.check(expected), Ok(()));
    }
}

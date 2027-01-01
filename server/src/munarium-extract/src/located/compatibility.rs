// SPDX-License-Identifier: Apache-2.0
//! Compare small generated workbooks with the former calamine reader.
use super::*;
use std::io::Write;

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

fn compare(format: WorkbookFormat, bytes: &[u8]) -> String {
    let old = match format {
        WorkbookFormat::Xls => read_eager::<_, calamine::Xls<_>>(Cursor::new(bytes)),
        WorkbookFormat::Ods => read_eager::<_, calamine::Ods<_>>(Cursor::new(bytes)),
        _ => unreachable!(),
    }
    .unwrap()
    .finish();
    let new = parse_workbook(format, bytes).unwrap();
    assert_eq!(new.extracted.text, old.extracted.text);
    assert_eq!(new.gap, old.gap);
    let cells = |doc: Located| {
        let Coordinates::Cells(spans) = doc.coordinates else {
            panic!("no cells")
        };
        spans
            .into_iter()
            .map(|s| (s.sheet, s.row, s.column, s.start, s.end, s.value_kind))
            .collect::<Vec<_>>()
    };
    let text = old.extracted.text.clone();
    assert_eq!(cells(new), cells(old));
    text
}
fn record(stream: &mut Vec<u8>, tag: u16, bytes: &[u8]) {
    stream.extend(tag.to_le_bytes());
    stream.extend((bytes.len() as u16).to_le_bytes());
    stream.extend(bytes);
}
fn cell(stream: &mut Vec<u8>, tag: u16, row: u16, column: u16, body: &[u8]) {
    let mut data = row.to_le_bytes().to_vec();
    data.extend(column.to_le_bytes());
    data.extend([0, 0]);
    data.extend(body);
    record(stream, tag, &data);
}
fn book(old: bool, globals: &[u8], sheets: &[(&str, Vec<u8>)]) -> Vec<u8> {
    let mut stream = Vec::new();
    let version = if old { 5 } else { 6 };
    record(&mut stream, 0x0809, &[0, version, 5, 0]);
    record(
        &mut stream,
        0x0042,
        &(if old { 1252u16 } else { 1200u16 }).to_le_bytes(),
    );
    stream.extend(globals);
    let mut offsets = vec![];
    for (name, _) in sheets {
        let mut data = vec![0, 0, 0, 0, 0, 0, name.len() as u8];
        if !old {
            data.push(0);
        }
        data.extend(name.as_bytes());
        offsets.push(stream.len() + 4);
        record(&mut stream, 0x0085, &data);
    }
    record(&mut stream, 0x000a, &[]);
    for ((_, body), offset) in sheets.iter().zip(offsets) {
        let start = stream.len() as u32;
        stream[offset..offset + 4].copy_from_slice(&start.to_le_bytes());
        record(&mut stream, 0x0809, &[0, version, 0x10, 0]);
        stream.extend(body);
        record(&mut stream, 0x000a, &[]);
    }
    let mut file = cfb::CompoundFile::create(Cursor::new(Vec::new())).unwrap();
    file.create_stream("/Workbook")
        .unwrap()
        .write_all(&stream)
        .unwrap();
    file.into_inner().into_inner()
}

#[test]
fn unordered_xls_rows_and_overwrites_match_calamine() {
    let mut first = Vec::new();
    cell(&mut first, 0x0203, 0, 0, &6.0f64.to_le_bytes());
    let mut late = vec![];
    for (r, c, v) in [(0, 0, 1.), (3, 1, 99.), (1, 0, 2.), (3, 1, 4.)] {
        cell(&mut late, 0x0203, r, c, &f64::to_le_bytes(v));
    }
    let data = book(false, &[], &[("Lake", first), ("Bay", late)]);
    assert_eq!(compare(WorkbookFormat::Xls, &data), "6\n1\n2\n4");
}
#[test]
fn xls_shared_rich_boolean_error_rk_formula_and_merge_match_calamine() {
    let mut globals = vec![];
    let mut sst = vec![1, 0, 0, 0, 1, 0, 0, 0, 4, 0, 8, 1, 0];
    sst.extend(b"Pier");
    sst.extend([0, 0, 0, 0]);
    record(&mut globals, 0xfc, &sst);
    record(&mut globals, 0xe0, &[0; 20]);
    let mut date_style = [0; 20];
    date_style[2] = 14;
    record(&mut globals, 0xe0, &date_style);
    let mut row = vec![];
    cell(&mut row, 0xfd, 0, 0, &[0; 4]);
    cell(&mut row, 0x205, 1, 0, &[1, 0]);
    cell(&mut row, 0x205, 1, 1, &[7, 1]);
    cell(&mut row, 0x27e, 2, 0, &((123u32 << 2) | 3).to_le_bytes());
    record(
        &mut row,
        0xbd,
        &[3, 0, 0, 0, 0, 0, 18, 0, 0, 0, 0, 0, 22, 0, 0, 0, 1, 0],
    );
    let mut formula = vec![0, 0, 0, 0, 0, 0, 255, 255, 0, 0, 0, 0, 0, 0];
    formula.extend([5, 0, 0x17, 2, 0, b'O', b'K']);
    cell(&mut row, 6, 4, 0, &formula);
    record(&mut row, 0x207, &[2, 0, 0, b'O', b'K']);
    // A date-formatted NUMBER is displayed by the old reader as a serial.
    let mut date = vec![5, 0, 0, 0, 1, 0];
    date.extend(45_000.0f64.to_le_bytes());
    record(&mut row, 0x203, &date);
    record(&mut row, 0xe5, &[1, 0, 0, 0, 0, 0, 0, 0, 1, 0]);
    let data = book(false, &globals, &[("Lake", row)]);
    assert_eq!(
        compare(WorkbookFormat::Xls, &data),
        "Pier\ntrue\n#DIV/0!\n1.23\n4\n5\nOK\n45000"
    );
}

#[test]
fn legacy_codepage_matches_calamine() {
    let mut row = vec![];
    cell(&mut row, 0x204, 0, 0, &[4, 0, b'C', b'a', b'f', 0xe9]);
    let data = book(true, &[], &[("Lake", row)]);
    assert_eq!(compare(WorkbookFormat::Xls, &data), "Café");
}

#[test]
fn ods_rich_text_dates_error_annotations_and_merged_cells_match_calamine() {
    let content = r#"<office:document-content><office:body><office:spreadsheet>
    <table:table table:name="Lake"><table:table-row>
    <table:table-cell office:value-type="string" table:number-columns-spanned="2"><text:p>Blue <text:span>Pier</text:span></text:p><office:annotation><text:p>Note</text:p></office:annotation></table:table-cell>
    <table:covered-table-cell/><table:table-cell office:value-type="date" office:date-value="2027-02-12"/>
    <table:table-cell office:value-type="boolean" office:boolean-value="true"/>
    </table:table-row></table:table>
    <table:table table:name="Bay"><table:table-row>
    <table:table-cell office:value-type="string" table:formula="of:=A1"><text:p>OK</text:p></table:table-cell>
    <table:table-cell office:value-type="string" calcext:value-type="error" office:string-value=""><text:p>#DIV/0!</text:p></table:table-cell>
    </table:table-row></table:table>
    </office:spreadsheet></office:body></office:document-content>"#;
    let bytes = super::tests::zipped(&[
        ("mimetype", "application/vnd.oasis.opendocument.spreadsheet"),
        (
            "META-INF/manifest.xml",
            r#"<manifest:manifest xmlns:manifest="urn:oasis:names:tc:opendocument:xmlns:manifest:1.0"/>"#,
        ),
        ("content.xml", content),
    ]);
    assert_eq!(
        compare(WorkbookFormat::Ods, &bytes),
        "Blue Pier\n2027-02-12\ntrue\nOK\n#DIV/0!"
    );
}

#[test]
fn default_pool_fits_all_upload_sizes() {
    let mut registry = ExtractorRegistry::new();
    registry.workbook_worker = Some(
        crate::IsolatedPdfExtractor::new(
            "unused".into(),
            crate::IsolatedPdfLimits::DEFAULT_PROFILE,
        )
        .unwrap(),
    );
    for path in ["lake.csv", "lake.xls", "lake.xlsx", "lake.ods"] {
        let needed = registry
            .spreadsheet_memory("application/octet-stream", path, 256 * 1024 * 1024)
            .unwrap();
        assert!(needed <= 1024 * 1024 * 1024, "{path} requires {needed}");
        #[cfg(target_pointer_width = "64")]
        {
            let first = if path.ends_with(".csv") {
                392_415_233
            } else {
                384 * 1024 * 1024 + 1
            };
            for size in [first - 1, first] {
                let charge = registry
                    .spreadsheet_memory("application/octet-stream", path, size)
                    .unwrap();
                assert_eq!(charge, 1024 * 1024 * 1024 + size - (first - 1), "{path}");
            }
        }
    }
}

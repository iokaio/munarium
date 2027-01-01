// SPDX-License-Identifier: Apache-2.0
use std::io::{self, Write};
use std::sync::Arc;

use crate::located::{workbook_failure, CellSpan, CellValueKind, Coordinates, Located};
use crate::workbook::{CACHE, CELL_LIMIT, COORDINATE, FORMULA, GRID_LIMIT, WORKBOOK};
use crate::{Extracted, ExtractionMethod, FailureClass};

use super::Cursor;
use munarium_limits::Limit;

const HEADER: &[u8] = b"MXW1";
const GAPS: &[&str] = &[
    "",
    WORKBOOK.code(),
    GRID_LIMIT.code(),
    COORDINATE.code(),
    FORMULA.code(),
    CACHE.code(),
];
const OVER_LIMIT: u8 = 3;
const MEASURED: [Limit; 4] = [
    Limit::WorkbookCells,
    Limit::XlsBytes,
    Limit::WorkbookArchive,
    Limit::WorkbookText,
];
const OVER_MEMORY: u8 = 2;

pub(super) enum Frame {
    Workbook(Located),
    OverMemory,
}

fn write_num(out: &mut impl Write, value: usize) -> io::Result<()> {
    let value = u32::try_from(value).map_err(|_| io::ErrorKind::InvalidData)?;
    out.write_all(&value.to_le_bytes())
}

pub(super) fn write(out: &mut impl Write, located: &Located) -> io::Result<()> {
    let gap = GAPS
        .iter()
        .position(|&gap| gap == located.gap.unwrap_or(""))
        .ok_or(io::ErrorKind::InvalidData)?;
    out.write_all(HEADER)?;
    out.write_all(&[gap as u8])?;
    let Coordinates::Cells(cells) = &located.coordinates else {
        return out.write_all(&[0]);
    };
    out.write_all(&[1])?;
    write_num(out, located.extracted.text.len())?;
    out.write_all(located.extracted.text.as_bytes())?;
    let mut previous = None;
    for cell in cells {
        let new_sheet = previous.is_none_or(|sheet| !Arc::ptr_eq(sheet, &cell.sheet));
        out.write_all(&[u8::from(new_sheet)])?;
        if new_sheet {
            write_num(out, cell.sheet.len())?;
            out.write_all(cell.sheet.as_bytes())?;
            previous = Some(&cell.sheet);
        }
        write_num(out, cell.start)?;
        write_num(out, cell.end)?;
        out.write_all(&cell.row.to_le_bytes())?;
        out.write_all(&cell.column.to_le_bytes())?;
        out.write_all(&[match cell.value_kind {
            CellValueKind::Literal => 0,
            CellValueKind::CachedFormula => 1,
            CellValueKind::Unknown => 2,
        }])?;
    }
    Ok(())
}

/// The parent accepts only a known identifier and an out-of-range size.
/// It formats the note locally and counts once in the serving process.
pub(super) fn write_limit(out: &mut impl Write, id: Limit, received: u64) -> io::Result<()> {
    let index = MEASURED
        .iter()
        .position(|&i| i == id)
        .ok_or(io::ErrorKind::InvalidData)?;
    out.write_all(HEADER)?;
    out.write_all(&[0, OVER_LIMIT, index as u8])?;
    out.write_all(&received.to_le_bytes())
}

pub(super) fn write_over_memory(out: &mut impl Write) -> io::Result<()> {
    out.write_all(HEADER)?;
    out.write_all(&[0, OVER_MEMORY])
}

pub(super) fn decode(bytes: &[u8]) -> Result<Frame, String> {
    let mut reader = Cursor { bytes, at: 0 };
    if reader.take(HEADER.len())? != HEADER {
        return Err("missing workbook frame header".into());
    }
    let gap = match reader.byte()? as usize {
        0 => None,
        index => Some(*GAPS.get(index).ok_or("invalid workbook gap")?),
    };
    match reader.byte()? {
        0 if reader.at == bytes.len() => {
            return Ok(Frame::Workbook(workbook_failure(
                FailureClass::ParserFailed,
                gap.ok_or("workbook failure has no gap")?,
            )))
        }
        1 => {}
        OVER_LIMIT if gap.is_none() => {
            let id = *MEASURED
                .get(reader.byte()? as usize)
                .ok_or("unexpected workbook limit")?;
            let received = u64::from_le_bytes(
                reader
                    .take(8)?
                    .try_into()
                    .map_err(|_| "invalid workbook size")?,
            );
            if reader.at != bytes.len() || received <= id.max() {
                return Err("invalid workbook limit result".into());
            }
            let mut result = workbook_failure(FailureClass::ParserFailed, GRID_LIMIT.code());
            result.extracted.note = Some(id.refusal(id.max(), Some(received)));
            return Ok(Frame::Workbook(result));
        }
        OVER_MEMORY if gap.is_none() && reader.at == bytes.len() => return Ok(Frame::OverMemory),
        _ => return Err("invalid workbook frame status".into()),
    }

    let len = reader.u32()? as usize;
    let text = reader.utf8(len)?;
    let mut sheet: Option<Arc<str>> = None;
    let mut cells = Vec::new();
    let mut previous_end = 0;
    while reader.at < bytes.len() {
        if cells.len() as u64 == CELL_LIMIT {
            return Err("too many workbook cells".into());
        }
        match reader.byte()? {
            0 => {}
            1 => {
                let len = reader.u32()? as usize;
                let name = reader.utf8(len)?;
                if name.is_empty() {
                    return Err("empty workbook sheet name".into());
                }
                sheet = Some(name.into());
            }
            _ => return Err("invalid workbook sheet flag".into()),
        }
        let start = reader.u32()? as usize;
        let end = reader.u32()? as usize;
        let row = reader.u32()?;
        let column = reader.u32()?;
        let value_kind = match reader.byte()? {
            0 => CellValueKind::Literal,
            1 => CellValueKind::CachedFormula,
            2 => CellValueKind::Unknown,
            _ => return Err("invalid workbook cell kind".into()),
        };
        if start >= end
            || start < previous_end
            || text.get(start..end).is_none()
            || row == 0
            || column == 0
        {
            return Err("invalid workbook cell span".into());
        }
        cells.push(CellSpan {
            start,
            end,
            sheet: sheet.clone().ok_or("missing workbook sheet")?,
            row,
            column,
            value_kind,
        });
        previous_end = end;
    }
    if previous_end != text.len() {
        return Err("workbook frame omits cell spans".into());
    }
    Ok(Frame::Workbook(Located {
        extracted: Extracted::ok(text, ExtractionMethod::Table, Vec::new()),
        coordinates: Coordinates::Cells(cells),
        partial: gap.is_some(),
        gap,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn measured_workbook_refusal_retains_gap_and_reports_only_valid_sizes() {
        for id in MEASURED {
            let mut bytes = vec![];
            write_limit(&mut bytes, id, id.max() + 1).unwrap();
            let Frame::Workbook(result) = decode(&bytes).unwrap() else {
                panic!()
            };
            assert_eq!(result.gap, Some("spreadsheet_grid_limit"));
            let note = result.extracted.note.unwrap();
            assert!(note.contains(id.definition().name));
            assert!(note.contains(&(id.max() + 1).to_string()));
            bytes.push(0);
            assert!(decode(&bytes).is_err());
            bytes.clear();
            write_limit(&mut bytes, id, id.max()).unwrap();
            assert!(decode(&bytes).is_err());
        }
    }

    #[test]
    fn round_trips_cells_and_rejects_invalid_spans() {
        let sheet: Arc<str> = "Harbor".into();
        let cell = |start, end, column| CellSpan {
            start,
            end,
            sheet: sheet.clone(),
            row: 1,
            column,
            value_kind: CellValueKind::CachedFormula,
        };
        let mut workbook = Located {
            extracted: Extracted::ok("é\n8".into(), ExtractionMethod::Table, Vec::new()),
            coordinates: Coordinates::Cells(vec![cell(0, 2, 1), cell(3, 4, 2)]),
            partial: true,
            gap: Some(CACHE.code()),
        };
        let mut frame = Vec::new();
        write(&mut frame, &workbook).unwrap();
        let Frame::Workbook(parsed) = decode(&frame).unwrap() else {
            panic!("expected a workbook frame");
        };
        assert_eq!(parsed.extracted.text, "é\n8");
        assert_eq!(parsed.gap, Some(CACHE.code()));
        let Coordinates::Cells(cells) = parsed.coordinates else {
            panic!("missing cells")
        };
        assert!(Arc::ptr_eq(&cells[0].sheet, &cells[1].sheet));
        assert!(decode(&frame[..frame.len() - 1]).is_err());
        workbook.coordinates = Coordinates::Cells(vec![cell(1, 4, 1)]);
        frame.clear();
        write(&mut frame, &workbook).unwrap();
        assert!(decode(&frame).is_err());
    }
}

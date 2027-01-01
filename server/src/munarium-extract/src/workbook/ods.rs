// SPDX-License-Identifier: Apache-2.0
//! Emit one row at a time. Empty repetitions advance coordinates without
//! allocating cells, and a repeated value is kept once until the row closes.
use super::{archive, attribute, check_ods, repeats, Check, WORKBOOK};
use crate::located::{CellValueKind, Table};
use quick_xml::events::{BytesStart, Event};
use std::io::{BufRead, BufReader};
use std::sync::Arc;

pub(crate) fn read(bytes: &[u8]) -> Check<Table> {
    check_ods(bytes)?;
    let mut zip = archive(bytes)?;
    let file = zip.by_name("content.xml").map_err(|_| WORKBOOK)?;
    let mut reader = quick_xml::Reader::from_reader(BufReader::new(file));
    reader.config_mut().expand_empty_elements = true;
    let mut buf = Vec::new();
    let mut table = Table::default();
    let mut sheet = None;
    let mut row = 1;
    let mut column = 1;
    let mut copies = 1;
    let mut values = Vec::new();
    loop {
        match reader.read_event_into(&mut buf).map_err(|_| WORKBOOK)? {
            Event::Start(e) => match e.name().as_ref() {
                b"table:table" => {
                    let name = decoded(&e, "table:name")?.ok_or(WORKBOOK)?;
                    if name.is_empty() {
                        table.mark_gap(WORKBOOK);
                    }
                    sheet = Some(Arc::<str>::from(name));
                    row = 1;
                }
                b"table:table-row" => {
                    copies = repeats(&e, b"table:number-rows-repeated")? as u32;
                    column = 1;
                }
                b"table:table-cell" | b"table:covered-table-cell" => {
                    let count = repeats(&e, b"table:number-columns-repeated")? as u32;
                    let kind = if attribute(&e, "table:formula")?.is_some_and(|s| !s.is_empty()) {
                        CellValueKind::CachedFormula
                    } else {
                        CellValueKind::Literal
                    };
                    let value = cell(&mut reader, &e)?;
                    if !value.trim().is_empty() {
                        values.push((column..column + count, value, kind));
                    } else if kind == CellValueKind::CachedFormula {
                        table.mark_gap(super::CACHE);
                    }
                    column += count;
                }
                _ => {}
            },
            Event::End(e) if e.name().as_ref() == b"table:table-row" => {
                let name = sheet.as_ref().ok_or(WORKBOOK)?;
                if !values.is_empty() && !name.is_empty() {
                    for r in row..row + copies {
                        for (columns, value, kind) in &values {
                            for c in columns.clone() {
                                table.cell(name, r, c, value, *kind)?;
                            }
                        }
                    }
                }
                row += copies;
                values.clear();
            }
            Event::End(e) if e.name().as_ref() == b"table:table" => sheet = None,
            Event::Eof => return Ok(table),
            _ => {}
        }
        buf.clear();
    }
}

fn decoded(e: &BytesStart<'_>, key: &str) -> Check<Option<String>> {
    attribute(e, key)?
        .map(|raw| {
            quick_xml::escape::unescape(&raw)
                .map(|s| s.into_owned())
                .map_err(|_| WORKBOOK)
        })
        .transpose()
}

fn cell(reader: &mut quick_xml::Reader<impl BufRead>, e: &BytesStart<'_>) -> Check<String> {
    let mut value = None;
    for key in [
        "office:value",
        "office:boolean-value",
        "office:date-value",
        "office:time-value",
        "office:string-value",
    ] {
        if let Some(raw) = decoded(e, key)? {
            value = Some(match key {
                "office:value" => raw.parse::<f64>().map_err(|_| WORKBOOK)?.to_string(),
                "office:boolean-value" => raw.eq_ignore_ascii_case("true").to_string(),
                _ => raw,
            });
            break;
        }
    }
    let mut buf = Vec::new();
    if !(value.is_none() && attribute(e, "office:value-type")?.as_deref() == Some("string")
        || value.as_deref() == Some("")
            && attribute(e, "calcext:value-type")?.as_deref() == Some("error"))
    {
        reader
            .read_to_end_into(e.name(), &mut buf)
            .map_err(|_| WORKBOOK)?;
        return Ok(value.unwrap_or_default());
    }
    let mut text = String::new();
    let mut first = true;
    loop {
        match reader.read_event_into(&mut buf).map_err(|_| WORKBOOK)? {
            Event::Start(tag) => match tag.name().as_ref() {
                b"office:annotation" => {
                    reader
                        .read_to_end_into(tag.name(), &mut Vec::new())
                        .map_err(|_| WORKBOOK)?;
                }
                b"text:p" => {
                    if !first {
                        text.push('\n');
                    }
                    first = false;
                }
                b"text:s" => {
                    text.extend(std::iter::repeat_n(' ', repeats(&tag, b"text:c")? as usize))
                }
                b"text:tab" => text.push('\t'),
                b"text:line-break" => text.push('\n'),
                _ => {}
            },
            Event::Text(t) => text.push_str(&t.xml10_content().map_err(|_| WORKBOOK)?),
            Event::CData(t) => text.push_str(&t.decode().map_err(|_| WORKBOOK)?),
            Event::GeneralRef(t) => {
                let entity = format!("&{};", t.decode().map_err(|_| WORKBOOK)?);
                text.push_str(&quick_xml::escape::unescape(&entity).map_err(|_| WORKBOOK)?);
            }
            Event::End(tag) if tag.name() == e.name() => return Ok(text),
            Event::Eof => return Err(WORKBOOK),
            _ => {}
        }
        buf.clear();
    }
}

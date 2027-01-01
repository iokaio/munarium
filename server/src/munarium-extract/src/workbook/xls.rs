// SPDX-License-Identifier: Apache-2.0
//! BIFF stores cells in row order. Retain one populated row for column
//! ordering, overwrites and the separate STRING record of a cached formula.
//! Only when preflight detects out-of-order records do we keep populated
//! positions across rows. The last value for a position wins.
use super::{le_u16, record, Check, CACHE, WORKBOOK};
use crate::located::{CellValueKind, Table};
use std::{collections::BTreeMap, sync::Arc};

pub(super) struct Decoder<'a> {
    legacy: Option<&'static encoding_rs::Encoding>,
    strings: &'a [String],
}

impl<'a> Decoder<'a> {
    pub(super) fn new(old: bool, page: u16, strings: &'a [String]) -> Check<Self> {
        Ok(Self {
            legacy: if old {
                Some(codepage::to_encoding(page).ok_or(WORKBOOK)?)
            } else {
                None
            },
            strings,
        })
    }

    fn text(&self, data: &[u8], count: usize) -> Check<String> {
        if count == 0 {
            return Ok(String::new());
        }
        if let Some(encoding) = self.legacy {
            return Ok(encoding
                .decode_without_bom_handling(data.get(..count).ok_or(WORKBOOK)?)
                .0
                .into_owned());
        }
        let (flags, data) = data.split_first().ok_or(WORKBOOK)?;
        if flags & 1 == 0 {
            return Ok(data
                .get(..count)
                .ok_or(WORKBOOK)?
                .iter()
                .copied()
                .map(char::from)
                .collect());
        }
        Ok(char::decode_utf16(
            data.get(..2 * count)
                .ok_or(WORKBOOK)?
                .as_chunks::<2>()
                .0
                .iter()
                .copied()
                .map(u16::from_le_bytes),
        )
        .map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER))
        .collect())
    }

    fn label(&self, data: &[u8]) -> Check<String> {
        let count = le_u16(data, 0)?;
        self.text(&data[2..], count.into())
    }

    pub(super) fn sheet(
        &self,
        table: &mut Table,
        name: &[u8],
        mut stream: &[u8],
        unordered: bool,
    ) -> Check<()> {
        let (count, name) = name.split_first().ok_or(WORKBOOK)?;
        let name: Arc<str> = self.text(name, (*count).into())?.into();
        if name.is_empty() {
            table.mark_gap(WORKBOOK);
            return Ok(());
        }
        let mut row = 0;
        let mut values = BTreeMap::new();
        let mut pending = None;
        let mut depth = 0u32;
        let mut started = false;
        while !stream.is_empty() {
            let (tag, data) = record(&mut stream)?;
            match tag {
                0x0809 if started => depth += 1,
                0x0809 => started = true,
                0x000a if depth > 0 => depth -= 1,
                _ if depth > 0 => {}
                0x000a => break,
                0x0207 => {
                    let column = pending.take().ok_or(WORKBOOK)?;
                    values.insert(
                        (row, column),
                        (self.label(data)?, CellValueKind::CachedFormula),
                    );
                }
                0x0203 | 0x0204 | 0x00d6 | 0x0205 | 0x027e | 0x00fd | 0x00bd | 0x0006 => {
                    if pending.take().is_some() {
                        table.mark_gap(CACHE);
                    }
                    let next = u32::from(le_u16(data, 0)?) + 1;
                    if !unordered && next != row {
                        emit(table, &name, &mut values)?;
                    }
                    row = next;
                    let column = u32::from(le_u16(data, 2)?) + 1;
                    if tag == 0x00bd {
                        // Preflight checked the final column and record width.
                        for (offset, item) in data[4..data.len() - 2]
                            .as_chunks::<6>()
                            .0
                            .iter()
                            .enumerate()
                        {
                            values.insert(
                                (row, column + offset as u32),
                                (rk(&item[2..])?, CellValueKind::Literal),
                            );
                        }
                        continue;
                    }
                    let body = data.get(6..).ok_or(WORKBOOK)?;
                    let mut kind = CellValueKind::Literal;
                    let value = match tag {
                        0x0203 => number(body)?,
                        0x0204 | 0x00d6 => self.label(body)?,
                        0x0205 => match body {
                            [v, 0, ..] => (*v != 0).to_string(),
                            [v, 1, ..] => error(*v)?,
                            _ => return Err(WORKBOOK),
                        },
                        0x027e => rk(body)?,
                        0x00fd => {
                            let index = u32::from_le_bytes(*body.first_chunk().ok_or(WORKBOOK)?);
                            self.strings.get(index as usize).ok_or(WORKBOOK)?.clone()
                        }
                        0x0006 => {
                            kind = CellValueKind::CachedFormula;
                            match body.first_chunk::<8>().ok_or(WORKBOOK)? {
                                [0, _, _, _, _, _, 255, 255] => {
                                    pending = Some(column);
                                    continue;
                                }
                                [1, _, v, _, _, _, 255, 255] => (*v != 0).to_string(),
                                [2, _, v, _, _, _, 255, 255] => error(*v)?,
                                [3, _, _, _, _, _, 255, 255] => String::new(),
                                [_, _, _, _, _, _, 255, 255] => return Err(WORKBOOK),
                                _ => number(body)?,
                            }
                        }
                        _ => return Err(WORKBOOK),
                    };
                    values.insert((row, column), (value, kind));
                }
                _ => {}
            }
        }
        if pending.is_some() {
            table.mark_gap(CACHE);
        }
        emit(table, &name, &mut values)
    }
}

fn emit(
    table: &mut Table,
    name: &Arc<str>,
    values: &mut BTreeMap<(u32, u32), (String, CellValueKind)>,
) -> Check<()> {
    for ((row, column), (value, kind)) in std::mem::take(values) {
        table.cell(name, row, column, &value, kind)?;
    }
    Ok(())
}

fn number(data: &[u8]) -> Check<String> {
    Ok(f64::from_le_bytes(*data.first_chunk().ok_or(WORKBOOK)?).to_string())
}

fn rk(data: &[u8]) -> Check<String> {
    let raw = u32::from_le_bytes(*data.first_chunk().ok_or(WORKBOOK)?);
    let value = if raw & 2 == 2 {
        f64::from((raw as i32) >> 2)
    } else {
        f64::from_bits(u64::from(raw & !3) << 32)
    };
    Ok(if raw & 1 == 1 { value / 100.0 } else { value }.to_string())
}

fn error(code: u8) -> Check<String> {
    use calamine::CellErrorType;
    Ok(match code {
        0 => CellErrorType::Null,
        7 => CellErrorType::Div0,
        15 => CellErrorType::Value,
        23 => CellErrorType::Ref,
        29 => CellErrorType::Name,
        36 => CellErrorType::Num,
        42 => CellErrorType::NA,
        43 => CellErrorType::GettingData,
        _ => return Err(WORKBOOK),
    }
    .to_string())
}

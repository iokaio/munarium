// SPDX-License-Identifier: Apache-2.0
//! Validate BIFF operands and decode shared strings across record boundaries.
use super::{le_u16, Check, GRID_LIMIT, WORKBOOK};

fn string_bytes(data: &[u8], count: usize, old_biff: bool) -> Check<usize> {
    if old_biff {
        return Ok(count);
    }
    let flags = *data.first().ok_or(WORKBOOK)?;
    Ok(1 + count * if flags & 1 == 0 { 1 } else { 2 })
}

pub(super) fn string(data: &[u8], old_biff: bool) -> Check<()> {
    let count = usize::from(le_u16(data, 0)?);
    if count == 0 && data.len() == 2 {
        return Ok(());
    }
    let payload = &data[2..];
    payload
        .get(..string_bytes(payload, count, old_biff)?)
        .ok_or(WORKBOOK)?;
    Ok(())
}

/// Validate the operands the pinned parser reads, before it can index them.
/// A leading PtgExp defers to a separately validated shared or array record.
pub(super) fn formula(data: &[u8], old_biff: bool) -> Check<bool> {
    let len = usize::from(le_u16(data, 0)?);
    let mut tokens = data.get(2..2 + len).ok_or(WORKBOOK)?;
    let shared = tokens.first() == Some(&1);
    while let Some((&tag, rest)) = tokens.split_first() {
        let width = match tag {
            0x01 => 4,
            0x03..=0x16 => 0,
            0x17 => {
                1 + string_bytes(
                    rest.get(1..).ok_or(WORKBOOK)?,
                    usize::from(rest[0]),
                    old_biff,
                )?
            }
            0x18 => 5,
            0x19 => match rest.first().ok_or(WORKBOOK)? {
                0x01 | 0x02 | 0x08 | 0x10 | 0x20 | 0x21 => 3,
                0x04 => 3 + 2 * (usize::from(le_u16(rest, 1)?) + 1),
                // The eager parser inserts each padding character into the
                // formula separately. Cached cell values need no such work.
                0x40 | 0x41 => return Err(GRID_LIMIT),
                _ => return Err(WORKBOOK),
            },
            0x1c | 0x1d => 1,
            0x1e | 0x21 | 0x41 | 0x61 => 2,
            0x1f => 8,
            0x20 | 0x40 | 0x60 => 7,
            0x22 | 0x42 | 0x62 => 3,
            0x23 | 0x43 | 0x63 => {
                let name = rest.first_chunk::<4>().ok_or(WORKBOOK)?;
                if u32::from_le_bytes(*name) == 0 {
                    return Err(WORKBOOK);
                }
                4
            }
            0x24 | 0x44 | 0x64 | 0x2a | 0x4a | 0x6a | 0x2c | 0x4c | 0x6c => {
                if old_biff {
                    3
                } else {
                    4
                }
            }
            0x25 | 0x45 | 0x65 | 0x2b | 0x4b | 0x6b | 0x2d | 0x4d | 0x6d => {
                if old_biff {
                    6
                } else {
                    8
                }
            }
            0x39 | 0x59 | 0x3a | 0x5a | 0x7a | 0x3c | 0x5c | 0x7c => 6,
            0x3b | 0x5b | 0x7b | 0x3d | 0x5d | 0x7d => 10,
            // The pinned parser stops on unsupported tokens. Preserve its
            // handling of these formulas while bounding all operands it reads.
            _ => break,
        };
        tokens = rest.get(width..).ok_or(WORKBOOK)?;
    }
    Ok(shared)
}

pub(super) fn shared_strings<'a>(
    first: &'a [u8],
    continuations: &[&'a [u8]],
    strings: &mut Vec<String>,
) -> Check<u64> {
    let mut chunks = continuations.iter().copied();
    let mut data = first.get(8..).ok_or(WORKBOOK)?;
    let mut longest = 0;
    loop {
        if data.is_empty() {
            let Some(next) = chunks.next() else {
                return Ok(longest);
            };
            data = next;
        }
        let ([a, b, flags], rest) = data.split_first_chunk::<3>().ok_or(WORKBOOK)?;
        let count = usize::from(u16::from_le_bytes([*a, *b]));
        longest = longest.max(count as u64);
        data = rest;
        let mut suffix = 0usize;
        if flags & 8 != 0 {
            suffix = 4 * usize::from(le_u16(data, 0)?);
            data = &data[2..];
        }
        if flags & 4 != 0 {
            let (length, rest) = data.split_first_chunk::<4>().ok_or(WORKBOOK)?;
            suffix = suffix
                .checked_add(u32::from_le_bytes(*length) as usize)
                .ok_or(WORKBOOK)?;
            data = rest;
        }
        let mut units = Vec::with_capacity(count);
        let mut left = count;
        let mut width = if flags & 1 == 0 { 1 } else { 2 };
        while left > 0 {
            let take = left.min(data.len() / width);
            if width == 1 {
                units.extend(data[..take].iter().copied().map(u16::from));
            } else {
                units.extend(
                    data[..take * 2]
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .copied()
                        .map(u16::from_le_bytes),
                );
            }
            data = &data[take * width..];
            left -= take;
            if left > 0 {
                if !data.is_empty() {
                    return Err(WORKBOOK);
                }
                let (flags, rest) = chunks
                    .next()
                    .and_then(<[u8]>::split_first)
                    .ok_or(WORKBOOK)?;
                width = if flags & 1 == 0 { 1 } else { 2 };
                data = rest;
            }
        }
        if strings.len() as u64 >= super::CELL_LIMIT {
            return Err(GRID_LIMIT);
        }
        strings.push(String::from_utf16_lossy(&units));
        while suffix > data.len() {
            suffix -= data.len();
            data = chunks.next().ok_or(WORKBOOK)?;
        }
        data = &data[suffix..];
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn string_lengths_must_fit_payload() {
        assert_eq!(string(&[2, 0, 0, b'A'], false), Err(WORKBOOK));
        assert_eq!(string(&[1, 0, 1, b'A'], false), Err(WORKBOOK));
        assert_eq!(string(&[1, 0, 1, b'A', 0], false), Ok(()));
        assert_eq!(string(&[1, 0, b'A'], true), Ok(()));
    }

    #[test]
    fn validates_sst_framing_and_continued_strings() {
        let mut first = vec![0; 8];
        first.extend([2, 0, 0, b'A']);
        assert_eq!(shared_strings(&first, &[], &mut Vec::new()), Err(WORKBOOK));
        assert_eq!(
            shared_strings(&first, &[&[]], &mut Vec::new()),
            Err(WORKBOOK)
        );
        let mut decoded = Vec::new();
        assert_eq!(shared_strings(&first, &[&[0, b'B']], &mut decoded), Ok(2));
        assert_eq!(decoded, ["AB"]);
    }

    #[test]
    fn refuses_truncated_operands_and_formula_padding() {
        assert_eq!(formula(&[1, 0, 0x1e], false), Err(WORKBOOK));
        assert_eq!(formula(&[4, 0, 0x19, 0x40, 0, 1], false), Err(GRID_LIMIT));
    }
}

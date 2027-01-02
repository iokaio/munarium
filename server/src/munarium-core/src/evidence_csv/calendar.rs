// SPDX-License-Identifier: Apache-2.0
//! Bounded observations from the validated data records. No text is retained.
use std::collections::BTreeMap;

pub const MAX_DATE_COLUMNS: usize = 4;
pub const MAX_DATE_YEARS: usize = 8;

#[derive(Default)]
pub struct ObservedDates {
    pub column: u32,
    pub missing: u64,
    pub invalid: u64,
    /// A bit for each observed month, January at bit zero.
    pub years: BTreeMap<u32, u16>,
    pub overflow: bool,
}

impl ObservedDates {
    fn add(&mut self, field: Option<&str>) {
        let Some(value) = field else {
            self.missing += 1;
            return;
        };
        let Some((year, month)) = iso_month(value) else {
            self.invalid += 1;
            return;
        };
        if self.years.len() == MAX_DATE_YEARS && !self.years.contains_key(&year) {
            self.overflow = true;
            return;
        }
        *self.years.entry(year).or_default() |= 1 << (month - 1);
    }
}

// CSV quote escapes cannot appear in a valid date. Check length before
// conversion so a large malformed field never needs its own allocation.
fn iso_month(value: &str) -> Option<(u32, u32)> {
    let b = value.as_bytes();
    if b.len() != 10 || b[4] != b'-' || b[7] != b'-' {
        return None;
    }
    fn number(bytes: &[u8]) -> Option<u32> {
        bytes.iter().try_fold(0, |n, &b| {
            b.is_ascii_digit().then(|| n * 10 + u32::from(b - b'0'))
        })
    }
    let y = number(&b[..4])?;
    let m = number(&b[5..7])?;
    chrono::NaiveDate::from_ymd_opt(y as i32, m, number(&b[8..])?)?;
    Some((y, m))
}

#[derive(Default)]
pub struct Calendar {
    columns: Vec<ObservedDates>,
    next: usize,
}

impl Calendar {
    /// Input ordinals are zero based and strictly increasing.
    pub fn new(columns: &[u32]) -> Option<Self> {
        if columns.len() > MAX_DATE_COLUMNS || columns.windows(2).any(|w| w[0] >= w[1]) {
            return None;
        }
        Some(Self {
            columns: columns
                .iter()
                .map(|&column| ObservedDates {
                    column,
                    ..Default::default()
                })
                .collect(),
            next: 0,
        })
    }

    pub fn into_columns(self) -> Vec<ObservedDates> {
        self.columns
    }

    pub(super) fn observe(&mut self, index: usize, field: Option<&str>) {
        if index == 0 {
            self.next = 0;
        }
        if let Some(date) = self.columns.get_mut(self.next) {
            if date.column as usize == index {
                date.add(field);
                self.next += 1;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn index_observes_only_marked_dates_and_reports_incomplete_years() {
        let mut data = String::from("text,day,other\n\"two\nlines\",\"2024-02-29\",2023-02-29\na,2024-12-01,\nb,2024-12-16,\"\"\n");
        for year in 2000..2009 {
            data.push_str(&format!("x,,{year}-01-01\n"));
        }
        let mut cal = Calendar::new(&[1, 2]).unwrap();
        super::super::index_csv_with_calendar(
            data.into_bytes(),
            &["text", "day", "other"],
            12,
            &mut cal,
        )
        .unwrap();
        let cols = cal.into_columns();
        assert_eq!(cols.len(), 2);
        assert_eq!(cols[0].years[&2024], 2 | 2048);
        assert_eq!(cols[0].missing, 9);
        assert_eq!((cols[1].invalid, cols[1].missing), (2, 1));
        assert_eq!(cols[1].years.len(), MAX_DATE_YEARS);
        assert!(cols[1].overflow);
    }
}

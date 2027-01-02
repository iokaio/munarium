// SPDX-License-Identifier: Apache-2.0
//! Optional observations about the artifact, independent of the guest value.
use munarium_compute_wire::{self as wire, v2};
use munarium_core::{
    evidence::{ColumnType, EvidenceManifest},
    evidence_csv::calendar::{MAX_DATE_COLUMNS, MAX_DATE_YEARS},
};
use prost::Message;
use serde_json::{json, Value};

fn declared(m: &EvidenceManifest) -> impl Iterator<Item = u32> + '_ {
    m.schema
        .columns
        .iter()
        .enumerate()
        .filter_map(|(i, c)| matches!(c.ty, ColumnType::Date).then_some(i as u32))
}

pub(super) fn request(m: &EvidenceManifest, open: &mut v2::Open) {
    open.date_columns = declared(m).take(MAX_DATE_COLUMNS).collect();
    if open.encoded_len() > wire::MAX_OPEN_BYTES {
        open.date_columns.clear();
    }
}

// Ignore absent (old worker) or inconsistent optional metadata. Expose only
// the requested ordinals. No malformed observation becomes evidence.
pub(super) fn summary(m: &EvidenceManifest, open: &v2::Open, done: &v2::Done) -> Option<Value> {
    if done.dates.is_empty()
        || done.dates.len() != open.date_columns.len()
        || !declared(m)
            .take(MAX_DATE_COLUMNS)
            .eq(open.date_columns.iter().copied())
    {
        return None;
    }
    let mut incomplete = declared(m).nth(MAX_DATE_COLUMNS).is_some();
    let mut columns = Vec::new();
    for (&id, d) in open.date_columns.iter().zip(&done.dates) {
        if id != d.column
            || d.years.len() > MAX_DATE_YEARS
            || (d.overflow && d.years.len() != MAX_DATE_YEARS)
        {
            return None;
        }
        let usable = done
            .rows_read
            .checked_sub(d.missing)?
            .checked_sub(d.invalid)?;
        let mut seen = 0;
        let mut years = Vec::new();
        let mut previous = None;
        for y in &d.years {
            if y.year > 9999
                || previous.is_some_and(|p| y.year <= p)
                || !(1..=4095).contains(&y.months)
            {
                return None;
            }
            previous = Some(y.year);
            seen += u64::from(y.months.count_ones());
            let months: Vec<u32> = (1..=12)
                .filter(|n| y.months & (1 << (n - 1)) != 0)
                .collect();
            years.push(json!({"year":y.year,"months":months}));
        }
        if seen + u64::from(d.overflow) > usable || (usable > 0 && years.is_empty()) {
            return None;
        }
        incomplete |= d.overflow || d.invalid != 0 || d.missing != 0;
        columns.push(json!({"column":id,"missing":d.missing,"invalid":d.invalid,
            "overflow":d.overflow,"years":years}));
    }
    Some(json!({"incomplete":incomplete,"columns":columns}))
}

pub(super) fn envelope(
    value: Value,
    calendar: Option<Value>,
    spare: usize,
    fits: impl Fn(&Value) -> bool,
) -> Option<Value> {
    if let Some(summary) = calendar {
        if summary.to_string().len() + r#","calendar":"#.len() <= spare {
            let mut with_dates = value.clone();
            with_dates["calendar"] = summary;
            let full = super::super::structured_result("derived", with_dates);
            if fits(&full) {
                return Some(full);
            }
        }
    }
    let plain = super::super::structured_result("derived", value);
    fits(&plain).then_some(plain)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn optional_calendar_cannot_displace_or_change_the_guest_result() {
        let value = json!({"result":0,"result_sha256":"unchanged"});
        let dates = Some(json!({"columns":[],"incomplete":true}));
        let plain = envelope(value.clone(), None, 0, |_| true).unwrap();
        let full = envelope(value.clone(), dates.clone(), 4096, |_| true).unwrap();
        assert_eq!(full["structuredContent"]["result"], 0);
        assert_eq!(full["structuredContent"]["calendar"]["incomplete"], true);
        let cap = plain.to_string().len();
        assert_eq!(
            envelope(value.clone(), dates.clone(), 4096, |v| v.to_string().len()
                <= cap)
            .unwrap(),
            plain
        );
        assert_eq!(
            envelope(value.clone(), dates.clone(), 0, |_| true).unwrap(),
            plain
        );
        assert!(envelope(value, dates, 4096, |_| false).is_none());
    }
}

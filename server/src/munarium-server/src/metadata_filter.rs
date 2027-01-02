// SPDX-License-Identifier: Apache-2.0
//! Request validation shared by search, turns and governed collection questions.
use crate::settings::values;
use munarium_core::{KernelError::InvalidInput, Result};
use munarium_retrieval::{inference::DocumentFilter, DocumentDates};
use serde_json::Value;

#[derive(Clone, Default)]
pub(crate) struct Filter {
    pub collection: Option<String>,
    pub documents: Option<DocumentFilter>,
    pub publications: Vec<String>,
}

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Scope {
    Search,
    Documents,
    Governed,
}

pub(crate) fn limits() -> std::result::Result<(usize, usize), String> {
    let count = values::METADATA_FILTER_MAX_VALUES.read()?;
    let bytes = values::METADATA_FILTER_MAX_VALUE_BYTES.read()?;
    check_limits(count, bytes)
}

pub(crate) fn check_limits(
    count: usize,
    bytes: usize,
) -> std::result::Result<(usize, usize), String> {
    munarium_limits::Limit::FilterValues.check(count as u64)?;
    munarium_limits::Limit::FilterValueBytes.check(bytes as u64)?;
    Ok((count, bytes))
}

pub(crate) fn parse(value: Option<&Value>, scope: Scope) -> Result<Filter> {
    let Some(value) = value else {
        return Ok(Filter::default());
    };
    let (count, bytes) = limits().map_err(InvalidInput)?;
    parse_bounded(value, scope, count, bytes)
}

fn parse_bounded(value: &Value, scope: Scope, count: usize, bytes: usize) -> Result<Filter> {
    let object = value
        .as_object()
        .filter(|o| !o.is_empty())
        .ok_or_else(|| InvalidInput("filter must be a nonempty object".into()))?;
    let mut result = Filter::default();
    let mut documents = DocumentFilter::default();
    for (key, value) in object {
        match key.as_str() {
            "collections" if scope == Scope::Search => {
                let name = value
                    .as_array()
                    .filter(|a| a.len() == 1)
                    .and_then(|a| a[0].as_str())
                    .filter(|s| !s.trim().is_empty())
                    .ok_or_else(|| {
                        InvalidInput(
                            "filter.collections requires exactly one collection per search".into(),
                        )
                    })?;
                result.collection = Some(name.to_owned());
                continue;
            }
            "source_path_prefixes" | "media_types" => (),
            "publication_ids" if scope == Scope::Governed => (),
            "publication_ids" => {
                return Err(InvalidInput(
                    "filter.publication_ids requires a governed collection question (/v1.2/query)"
                        .into(),
                ))
            }
            "document_date" => {
                documents.dates = Some(dates(value)?);
                continue;
            }
            _ => return Err(InvalidInput(format!("unknown filter member {key}"))),
        }
        let list = value
            .as_array()
            .filter(|l| !l.is_empty() && l.len() <= count)
            .ok_or_else(|| InvalidInput(format!("filter.{key} requires 1 to {count} strings")))?;
        for item in list {
            let Some(text) = item
                .as_str()
                .filter(|s| !s.trim().is_empty() && s.len() <= bytes && !s.contains('\0'))
            else {
                return Err(InvalidInput(format!(
                    "filter.{key} values must be nonempty strings of at most {bytes} UTF-8 bytes"
                )));
            };
            match key.as_str() {
                "source_path_prefixes" => {
                    // A final separator selects a directory. All other path rules apply.
                    let path = text.strip_suffix('/').unwrap_or(text);
                    munarium_core::sources::validate_path(path).map_err(|_| {
                        InvalidInput("malformed filter.source_path_prefixes path".into())
                    })?;
                    documents.prefixes.push(text.to_owned());
                }
                "media_types" => documents.media_types.push(text.to_owned()),
                _ => result.publications.push(text.to_owned()),
            }
        }
    }
    if scope == Scope::Search && result.collection.is_none() {
        return Err(InvalidInput(
            "filter.collections requires exactly one collection per search".into(),
        ));
    }
    if object.len() > usize::from(result.collection.is_some()) {
        result.documents = Some(documents);
    }
    Ok(result)
}

/// An inclusive range of document dates, open at one end at most.
fn dates(value: &Value) -> Result<DocumentDates> {
    let range = value.as_object().filter(|o| !o.is_empty()).ok_or_else(|| {
        InvalidInput("filter.document_date requires an object with from, to or both".into())
    })?;
    let mut dates = DocumentDates::default();
    for (key, value) in range {
        let bound = match key.as_str() {
            "from" => &mut dates.from,
            "to" => &mut dates.to,
            _ => {
                return Err(InvalidInput(format!(
                    "unknown filter.document_date member {key}"
                )))
            }
        };
        let text = value
            .as_str()
            .filter(|text| munarium_core::sources::is_calendar_date(text))
            .ok_or_else(|| {
                InvalidInput(format!(
                    "filter.document_date.{key} must be a calendar date written YYYY-MM-DD"
                ))
            })?;
        *bound = Some(text.to_owned());
    }
    // Text order is date order in this fixed form.
    if matches!((&dates.from, &dates.to), (Some(from), Some(to)) if from > to) {
        return Err(InvalidInput(
            "filter.document_date.from must not be after filter.document_date.to".into(),
        ));
    }
    Ok(dates)
}

pub(crate) fn wire(text: &str) -> Result<Option<Value>> {
    if text.is_empty() {
        return Ok(None);
    }
    serde_json::from_str(text)
        .map(Some)
        .map_err(|_| InvalidInput("filter_json must contain a JSON object".into()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn metadata_filter_bounds_and_literal_paths() {
        for value in [
            json!({"media_types":["a","b"]}),
            json!({"media_types":["éé"]}),
            json!({"source_path_prefixes":["/"]}),
            json!({"source_path_prefixes":[".."]}),
            json!({"source_path_prefixes":["a\\b"]}),
            json!({"source_path_prefixes":["a//"]}),
            json!({"media_types":[]}),
            json!({"publication_ids":["p"]}),
            json!({"unknown":["x"]}),
            json!({"document_date":{"from":"2026-01-01","until":"2025-01-01"}}),
            json!({"document_date":{"from":"2026-01-02","to":"2026-01-01"}}),
            json!({"document_date":{"to":"2025-02-29"}}),
            json!({"document_date":{}}),
            json!({"document_dates":{"from":"2026-01-01"}}),
        ] {
            assert!(
                parse_bounded(&value, Scope::Documents, 1, 3).is_err(),
                "{value}"
            );
        }
        let filter = parse_bounded(
            &json!({"source_path_prefixes":["%_*","é/"]}),
            Scope::Documents,
            2,
            3,
        )
        .unwrap();
        assert_eq!(filter.documents.unwrap().prefixes, ["%_*", "é/"]);
    }
}

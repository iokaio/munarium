// SPDX-License-Identifier: Apache-2.0
//! Provenance of a completed narrative. A verified pair proves where each
//! quotation came from, never that the model's interpretation is correct.

use crate::statement_support;
use munarium_api_types as dto;
use munarium_core::{KernelError, Result};
use munarium_limits::Limit;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

pub(crate) const INSTRUCTIONS: &str = r#"
Return one JSON object {"answer":"...","conflicts":[{"left":{"citation_id":"collection/chunk","quote":"..."},"right":{"citation_id":"collection/chunk","quote":"..."}}]}.
In answer, keep different accounts separate. Cite each statement with [citation_id] for each document used.
Propose a conflict only for incompatible accounts from different collections. Copy each quote exactly from that document_hit. Use an empty array if you find none."#;

/// The proposals of a structured reply, which keeps its other fields for the
/// checks of an ordinary answer.
pub(crate) fn take_conflicts(text: &mut String) -> Result<Vec<Value>> {
    Limit::ComparisonBytes
        .check(text.len() as u64)
        .map_err(KernelError::Provider)?;
    let Ok(Value::Object(mut reply)) = serde_json::from_str::<Value>(text) else {
        return Ok(vec![]);
    };
    let conflicts = reply.remove("conflicts");
    *text = Value::Object(reply).to_string();
    match conflicts {
        Some(Value::Array(pairs)) => Ok(pairs),
        // Without the list nobody may read the report as a comparison.
        _ => Err(KernelError::Provider(
            "answer response has no list of conflicts".into(),
        )),
    }
}

/// Keep the side channel out of the narrative, verification loop and audit.
/// Plain answers still get attribution. Never infer a pair from prose.
pub(crate) fn extract(text: &mut String) -> Result<Vec<Value>> {
    Limit::ComparisonBytes
        .check(text.len() as u64)
        .map_err(KernelError::Provider)?;
    let raw = text.trim();
    let raw = raw
        .strip_prefix("```json\n")
        .or_else(|| raw.strip_prefix("```\n"))
        .and_then(|body| body.strip_suffix("```"))
        .unwrap_or(raw);
    let Ok(mut value) = serde_json::from_str::<Value>(raw) else {
        return Ok(vec![]);
    };
    let Some(answer) = value["answer"].as_str() else {
        return Ok(vec![]);
    };
    if answer.trim().is_empty() {
        return Err(KernelError::Provider(
            "empty multi-collection answer".into(),
        ));
    }
    *text = answer.to_owned();
    Ok(value
        .get_mut("conflicts")
        .and_then(Value::as_array_mut)
        .map(std::mem::take)
        .unwrap_or_default())
}

/// One passage that the model received. `id` is its citation ID. A statement
/// may use another unambiguous label, a side of a conflict only the ID.
#[derive(Clone)]
pub(crate) struct Document<'a> {
    pub id: String,
    pub collection: &'a str,
    pub chunk_id: &'a str,
    pub version: &'a str,
    pub text: &'a str,
}

impl Document<'_> {
    fn citation(&self) -> dto::CollectionCitationDto {
        dto::CollectionCitationDto {
            collection: self.collection.into(),
            chunk_id: self.chunk_id.into(),
            index_version: self.version.into(),
        }
    }
}

/// Use the same unambiguous labels as statement support. Require a whole
/// envelope whose pin and text agree with the returned hit. A layer may
/// repeat a document, but two different pins must never be conflated.
fn documents<'a>(
    context: &str,
    hits: &'a [dto::TurnHitDto],
    envelopes: &'a [dto::CollectionEnvelopeDto],
) -> BTreeMap<String, Document<'a>> {
    let labels = statement_support::served(context, hits);
    let mut pins = BTreeMap::new();
    for line in context.lines() {
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let Some(id) = value["citation_id"].as_str() else {
            continue;
        };
        let Some(&Some(hit)) = labels.get(id) else {
            continue;
        };
        let pin = &value["historical_pin"];
        if value["source_role"] != "document_hit"
            || pin["collection"] != hit.collection
            || value["content"]["text"] != hit.text
            || id != format!("{}/{}", hit.collection, hit.chunk_id)
        {
            continue;
        }
        let Some(envelope) = envelopes.iter().find(|e| {
            e.collection == hit.collection
                && pin["index_version"] == e.envelope.index_version
                && !e.envelope.index_version.is_empty()
                && e.envelope.chunk_ids.contains(&hit.chunk_id)
        }) else {
            continue;
        };
        let version = envelope.envelope.index_version.as_str();
        pins.entry(id.to_owned())
            .and_modify(|prior: &mut Option<&str>| {
                if *prior != Some(version) {
                    *prior = None;
                }
            })
            .or_insert(Some(version));
    }
    labels
        .into_iter()
        .filter_map(|(label, hit)| {
            let hit = hit?;
            let id = format!("{}/{}", hit.collection, hit.chunk_id);
            let version = (*pins.get(&id)?)?;
            let document = Document {
                id,
                collection: &hit.collection,
                chunk_id: &hit.chunk_id,
                version,
                text: &hit.text,
            };
            Some((label, document))
        })
        .collect()
}

fn side(value: &Value, docs: &BTreeMap<String, Document<'_>>) -> Option<dto::ConflictSideDto> {
    let id = value["citation_id"].as_str()?;
    let doc = docs.get(id)?;
    let quote = value["quote"].as_str()?;
    if id != doc.id
        || Limit::ComparisonQuote.check(quote.len() as u64).is_err()
        || quote.trim().is_empty()
        || !doc.text.contains(quote)
    {
        return None;
    }
    Some(dto::ConflictSideDto {
        collection: doc.collection.into(),
        chunk_id: doc.chunk_id.into(),
        index_version: doc.version.into(),
        quote: quote.into(),
    })
}

pub(crate) struct Evidence<'a> {
    pub context: &'a str,
    pub hits: &'a [dto::TurnHitDto],
    pub envelopes: &'a [dto::CollectionEnvelopeDto],
    pub visible: &'a BTreeMap<String, String>,
    pub searched: &'a [String],
    pub partial: bool,
}

impl Evidence<'_> {
    pub(crate) fn report(&self, answer: &str, proposals: &[Value]) -> dto::MultiCollectionDto {
        let docs = documents(self.context, self.hits, self.envelopes);
        let not_searched: Vec<_> = self
            .visible
            .keys()
            .filter(|name| !self.searched.contains(name))
            .cloned()
            .collect();
        let partial = self.partial || !not_searched.is_empty();
        // Unknown names and hidden names have exactly the same effect.
        // Neither consumes a comparison slot or contributes to a count.
        let outside = |id: &str| {
            id.split_once('/')
                .is_some_and(|(name, _)| !self.visible.contains_key(name))
        };
        attribute(&docs, answer, proposals, outside, not_searched, partial)
    }
}

/// The report for an answer without a session. The model saw the passages
/// under their position, `p1` onwards. An ID outside them is one unverified
/// side, whatever it says, so it tells the caller nothing about other names.
pub(crate) fn stateless(
    passages: Vec<Document<'_>>,
    answer: &str,
    proposals: &[Value],
    not_searched: Vec<String>,
) -> dto::MultiCollectionDto {
    let docs = passages.into_iter().map(|d| (d.id.clone(), d)).collect();
    let partial = !not_searched.is_empty();
    attribute(&docs, answer, proposals, |_| false, not_searched, partial)
}

/// The same rules for both kinds of question. `outside` names the citation
/// IDs whose proposal is ignored as a whole.
fn attribute(
    docs: &BTreeMap<String, Document<'_>>,
    answer: &str,
    proposals: &[Value],
    outside: impl Fn(&str) -> bool,
    not_searched: Vec<String>,
    partial: bool,
) -> dto::MultiCollectionDto {
    let compared: BTreeSet<String> = docs.values().map(|d| d.collection.into()).collect();
    let mut report = dto::MultiCollectionDto {
        compared: compared.into_iter().collect(),
        partial,
        not_searched,
        exhaustive: false,
        unverified: 0,
        statements: vec![],
        conflicts: vec![],
    };
    for span in statement_support::split::split(answer)
        .into_iter()
        .filter(|s| s.statement)
    {
        let mut citations = vec![];
        let mut seen = BTreeSet::new();
        let mut rest = &answer[span.start..span.end];
        while let Some((_, after)) = rest.split_once('[') {
            let Some((label, tail)) = after.split_once(']') else {
                break;
            };
            rest = tail;
            if let Some(doc) = docs.get(label.trim()) {
                if seen.insert((doc.collection, doc.chunk_id)) {
                    citations.push(doc.citation());
                }
            }
        }
        report.statements.push(dto::AttributedStatementDto {
            start: span.start as u32,
            end: span.end as u32,
            uncited: citations.is_empty(),
            citations,
        });
    }
    let mut attempts = 0;
    for pair in proposals {
        if ["left", "right"]
            .iter()
            .any(|key| pair[*key]["citation_id"].as_str().is_some_and(&outside))
        {
            continue;
        }
        attempts += 1;
        if Limit::ComparisonPairs.check(attempts).is_err() {
            break;
        }
        let Some((left, right)) = side(&pair["left"], docs).zip(side(&pair["right"], docs)) else {
            report.unverified += 1;
            continue;
        };
        if left.collection != right.collection
            && !left
                .quote
                .split_whitespace()
                .eq(right.quote.split_whitespace())
        {
            report
                .conflicts
                .push(dto::CollectionConflictDto { left, right });
        }
    }
    report
}

pub(crate) fn denied() -> KernelError {
    KernelError::Forbidden("session access required".into())
}

// A collection may have changed while the provider was completing.
pub(crate) async fn check_current(
    state: &crate::state::AppState,
    access: &munarium_access::AccessCtx,
    visible: &BTreeMap<String, String>,
    envelopes: &[dto::CollectionEnvelopeDto],
    hits: &[dto::TurnHitDto],
) -> Result<()> {
    let retrieval = state.retrieval_for(&access.tenant_id)?;
    for (name, id) in visible {
        let current = retrieval
            .collection_by_name(name)
            .await
            .map_err(|_| denied())?;
        if current.id != *id
            || current.status != "active"
            || !access.permits(current.access_level, &current.compartments)
        {
            return Err(denied());
        }
        retrieval.assert_scope_readable("collection", id).await?;
    }
    for envelope in envelopes {
        let id = visible.get(&envelope.collection).ok_or_else(denied)?;
        retrieval
            .assert_collection_version_readable(id, &envelope.envelope.index_version)
            .await?;
    }
    retrieval
        .assert_sources_readable(&hits.iter().map(|h| h.source_id.clone()).collect::<Vec<_>>())
        .await
}

#[cfg(test)]
mod tests;

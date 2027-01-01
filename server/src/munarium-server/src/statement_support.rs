// SPDX-License-Identifier: Apache-2.0
//! A match measures relevance to cited passages. It cannot establish truth.

pub(crate) mod split;
#[cfg(test)]
mod tests;

use crate::{error::CustomError, inference::Governor, state::AppState};
use munarium_access::AccessCtx;
use munarium_api_types::{StatementLimitsDto, StatementResultDto, StatementSupportDto, TurnHitDto};
use munarium_core::inference::{FailureKind, InferenceFailure, RerankCall};
use munarium_retrieval::inference::{rerank_query, InferenceGovernor, RerankStage};
use munarium_runbooks::StatementSupport;
use std::{
    collections::{BTreeMap, BTreeSet},
    time::Instant,
};

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Settings {
    model_revision: String,
    weak: f64,
    supported: f64,
}

impl Settings {
    pub(crate) fn parse(value: &str) -> Result<Option<Self>, String> {
        if value.trim().is_empty() {
            return Ok(None);
        }
        let error =
            "MUNARIUM_STATEMENT_SUPPORT_LIMITS requires model_revision and finite weak < supported";
        let settings: Self = serde_json::from_str(value).map_err(|_| error.to_owned())?;
        if settings.model_revision.is_empty()
            || settings.model_revision.contains(char::is_whitespace)
            || !settings.weak.is_finite()
            || !settings.supported.is_finite()
            || settings.weak >= settings.supported
        {
            return Err(error.into());
        }
        Ok(Some(settings))
    }

    fn matches(&self, stage: &RerankStage) -> bool {
        self.model_revision == stage.identity()
    }
}

pub(crate) fn current(state: &AppState, s: &StatementSupportDto) -> bool {
    s.results.iter().all(|row| {
        row.result == "not_statement"
            || state.statement_support.as_ref().is_some_and(|settings| {
                row.model_revision.as_ref() == Some(&settings.model_revision)
                    && row.limits.as_ref().is_some_and(|limits| {
                        limits.weak == settings.weak && limits.supported == settings.supported
                    })
            })
    })
}

fn classify(value: f64, limits: StatementLimitsDto) -> &'static str {
    if value >= limits.supported {
        "supported"
    } else if value >= limits.weak {
        "weak"
    } else {
        "unsupported"
    }
}

fn reason(failure: InferenceFailure) -> &'static str {
    match failure.kind {
        FailureKind::BudgetExhausted => "budget_exhausted",
        FailureKind::DeadlineExceeded => "timeout",
        FailureKind::InputTooLarge => "passage_too_long",
        FailureKind::Unavailable => "unreachable",
        FailureKind::InvalidResponse if failure.reason == "model_mismatch" => "model_revision",
        FailureKind::InvalidResponse => "invalid_response",
        FailureKind::Disabled | FailureKind::Unconfigured | FailureKind::ProbeFailed => {
            "not_enrolled"
        }
    }
}

async fn score(
    stage: &RerankStage,
    sentence: &str,
    documents: &[&str],
    deadline: Instant,
) -> Result<f64, &'static str> {
    if documents.iter().any(|d| d.len() > stage.max_document_bytes) {
        return Err("passage_too_long");
    }
    let endpoint = stage.endpoint.as_ref().map_err(|f| reason(*f))?;
    let query = rerank_query(stage.instruction.as_deref(), sentence);
    let mut best = f64::NEG_INFINITY;
    for batch in documents.chunks(stage.max_candidates) {
        if Instant::now() >= deadline {
            return Err("timeout");
        }
        let documents: Vec<_> = batch.iter().map(|s| s.to_string()).collect();
        let reply = endpoint
            .rerank(RerankCall {
                query: &query,
                model: &stage.model,
                documents: &documents,
                deadline,
            })
            .await
            .map_err(reason)?;
        if Instant::now() >= deadline {
            return Err("timeout");
        }
        if reply.scores.len() != documents.len() || !reply.scores.iter().all(|v| v.is_finite()) {
            return Err("invalid_response");
        }
        best = reply.scores.into_iter().fold(best, f64::max);
    }
    best.is_finite().then_some(best).ok_or("invalid_response")
}

// The composer admits whole JSON envelopes only. A substring of a document
// (even one that looks exactly like a second label) cannot add a citation.
pub(crate) fn served<'a>(
    context: &str,
    hits: &'a [TurnHitDto],
) -> BTreeMap<String, Option<&'a TurnHitDto>> {
    let ids: BTreeSet<_> = context
        .lines()
        .filter_map(|line| {
            let value: serde_json::Value = serde_json::from_str(line).ok()?;
            if value["source_role"] != "document_hit" {
                return None;
            }
            Some(value["citation_id"].as_str()?.to_string())
        })
        .collect();
    let mut labels = BTreeMap::new();
    for hit in hits {
        let id = format!("{}/{}", hit.collection, hit.chunk_id);
        if ids.contains(&id) {
            for key in [id, hit.source_path.clone()] {
                labels
                    .entry(key)
                    .and_modify(|existing: &mut Option<&TurnHitDto>| {
                        if existing.is_some_and(|other| {
                            other.collection != hit.collection || other.chunk_id != hit.chunk_id
                        }) {
                            *existing = None
                        }
                    })
                    .or_insert(Some(hit));
            }
        }
    }
    labels
}

fn citations<'a>(
    mut text: &str,
    labels: &BTreeMap<String, Option<&'a TurnHitDto>>,
) -> Result<(String, Vec<&'a TurnHitDto>), &'static str> {
    let mut cited: Vec<&TurnHitDto> = Vec::new();
    let mut sentence = String::new();
    while let Some((prefix, after)) = text.split_once('[') {
        let Some((raw, rest)) = after.split_once(']') else {
            break;
        };
        sentence.push_str(prefix);
        let key = raw.trim();
        if key.contains('/') || labels.contains_key(key) {
            let hit = labels
                .get(key)
                .copied()
                .flatten()
                .ok_or("passage_not_readable")?;
            if !cited.iter().any(|&h| std::ptr::eq::<TurnHitDto>(h, hit)) {
                cited.push(hit);
            }
        } else {
            sentence.push_str(&text[prefix.len()..text.len() - rest.len()]);
        }
        text = rest;
    }
    sentence.push_str(text);
    Ok((sentence.trim().to_owned(), cited))
}

pub(crate) struct Check<'a> {
    settings: Option<&'a Settings>,
    state: &'a AppState,
    access: &'a AccessCtx,
    labels: BTreeMap<String, Option<&'a TurnHitDto>>,
    collections: &'a BTreeMap<String, String>,
    started: Instant,
}

impl Check<'_> {
    async fn statement(
        &self,
        text: &str,
        result: &mut StatementResultDto,
    ) -> Result<&'static str, &'static str> {
        let (sentence, cited) = citations(text, &self.labels)?;
        if cited.is_empty() {
            result.reason = Some("uncited".into());
            return Ok("unsupported");
        }
        if !sentence.chars().any(char::is_alphanumeric) {
            result.reason = Some("no_claim".into());
            return Ok("unsupported");
        }
        result.passages = cited.len() as u32;
        let mut groups: BTreeMap<&str, Vec<&TurnHitDto>> = BTreeMap::new();
        for hit in cited {
            groups.entry(&hit.collection).or_default().push(hit);
        }
        let access = self.access;
        let governor = Governor {
            runtime: self.state.inference.clone(),
            tenant: access.tenant_id.clone(),
            decided: Default::default(),
        };
        let retrieval = self
            .state
            .retrieval_for(&access.tenant_id)
            .map_err(|_| "passage_not_readable")?;
        let mut plans = Vec::new();
        let mut deadline = None;
        for (name, hits) in groups {
            let id = self.collections.get(name).ok_or("passage_not_readable")?;
            let info = retrieval
                .collection_by_name(name)
                .await
                .map_err(|_| "passage_not_readable")?;
            if info.id != *id
                || info.status != "active"
                || !access.permits(info.access_level, &info.compartments)
            {
                return Err("passage_not_readable");
            }
            retrieval
                .assert_scope_readable("collection", id)
                .await
                .map_err(|_| "passage_not_readable")?;
            retrieval
                .assert_sources_readable(
                    &hits.iter().map(|h| h.source_id.clone()).collect::<Vec<_>>(),
                )
                .await
                .map_err(|_| "passage_not_readable")?;
            let plan = governor
                .plan(id, &access.uid)
                .await
                .map_err(|_| "not_enrolled")?
                .ok_or("not_enrolled")?;
            let stage = plan.rerank.ok_or("not_enrolled")?;
            result.model_revision = Some(stage.identity());
            let settings = self.settings.ok_or("missing_limits")?;
            if !settings.matches(&stage) {
                // A previous collection's limits do not describe this revision.
                result.limits = None;
                return Err("model_revision");
            }
            result.limits = Some(StatementLimitsDto {
                weak: settings.weak,
                supported: settings.supported,
            });
            let until = self.started + plan.timeout;
            deadline = Some(deadline.map_or(until, |d: Instant| d.min(until)));
            let documents: Vec<_> = hits.iter().map(|h| h.text.as_str()).collect();
            if documents.iter().any(|d| d.len() > stage.max_document_bytes) {
                return Err("passage_too_long");
            }
            plans.push((stage, documents));
        }
        let deadline = deadline.ok_or("not_enrolled")?;
        let mut best = f64::NEG_INFINITY;
        for (stage, documents) in plans {
            best = best.max(score(&stage, &sentence, &documents, deadline).await?);
        }
        Ok(classify(best, result.limits.ok_or("missing_limits")?))
    }
}

impl<'a> Check<'a> {
    pub(crate) fn new(
        state: &'a AppState,
        access: &'a AccessCtx,
        collections: &'a BTreeMap<String, String>,
        context: &str,
        hits: &'a [TurnHitDto],
        settings: Option<&'a Settings>,
    ) -> Self {
        Self {
            state,
            access,
            collections,
            labels: served(context, hits),
            started: Instant::now(),
            settings,
        }
    }

    pub(crate) async fn run(self, mode: StatementSupport, answer: &str) -> StatementSupportDto {
        let strict = mode == StatementSupport::Refuse;
        let mut receipt = StatementSupportDto {
            mode: if strict { "refuse" } else { "disclose" }.into(),
            refused: false,
            supported: 0,
            weak: 0,
            unsupported: 0,
            not_checked: 0,
            not_statement: 0,
            results: vec![],
        };
        for span in split::split(answer) {
            let mut row = StatementResultDto {
                start: span.start as u32,
                end: span.end as u32,
                result: String::new(),
                reason: None,
                passages: 0,
                model_revision: None,
                limits: None,
            };
            let outcome = if span.statement {
                self.statement(&answer[span.start..span.end], &mut row)
                    .await
            } else {
                Ok("not_statement")
            };
            let result = match outcome {
                Ok(label) => label,
                Err(reason) => {
                    row.reason = Some(reason.into());
                    "not_checked"
                }
            };
            match result {
                "supported" => receipt.supported += 1,
                "weak" => receipt.weak += 1,
                "unsupported" => receipt.unsupported += 1,
                "not_statement" => receipt.not_statement += 1,
                _ => receipt.not_checked += 1,
            }
            row.result = result.into();
            receipt.results.push(row);
        }
        receipt.refused = strict && (receipt.weak + receipt.unsupported + receipt.not_checked > 0);
        receipt
    }
}

pub(crate) fn refusal(receipt: &StatementSupportDto) -> CustomError {
    let reasons = receipt
        .results
        .iter()
        .filter_map(|r| r.reason.as_deref())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>()
        .join(",");
    CustomError {
        slug: "statement-support-refused",
        status: axum::http::StatusCode::FAILED_DEPENDENCY,
        code: tonic::Code::FailedPrecondition,
        title: "statement support required",
        detail: format!(
            "Answer withheld. weak={} unsupported={} not_checked={} reasons=[{}]",
            receipt.weak, receipt.unsupported, receipt.not_checked, reasons
        ),
    }
}

pub(crate) async fn check_history(
    state: &AppState,
    access: &AccessCtx,
    session: &munarium_api_types::SessionResponse,
) -> munarium_core::Result<()> {
    let name = session
        .runbook_ref
        .split_once('@')
        .map_or(session.runbook_ref.as_str(), |(name, _)| name);
    if session.turns.iter().any(|turn| {
        turn.completion.as_ref().is_some_and(|v| {
            v.get("statement_support").is_some()
                || v.get("multi_collection").is_some()
                || v.get("certification").is_some()
        })
    }) && (!access.permits(session.access_level, &session.compartments)
        || !access.permits_runbook(name))
    {
        return Err(crate::multi_collection::denied());
    }
    check_report_access(state, access, &session.turns).await
}

/// One lookup for the whole returned transcript or MCP page. A report
/// retains the original quotations, so either return it intact or refuse.
pub(crate) async fn check_report_access(
    state: &AppState,
    access: &AccessCtx,
    turns: &[munarium_api_types::SessionTurnDto],
) -> munarium_core::Result<()> {
    use crate::multi_collection::denied;
    use serde::Deserialize;
    let mut names = BTreeSet::new();
    let mut reviews = BTreeSet::new();
    for turn in turns {
        // A turn keeps its merged hits and the provenance from each search.
        // A collection can supply a passage that drops out of the merge.
        // An empty search still has an envelope but no passage to protect.
        for hit in turn.hits.as_array().ok_or_else(denied)? {
            names.insert(hit["collection"].as_str().ok_or_else(denied)?.to_owned());
        }
        for entry in turn.envelope.as_array().ok_or_else(denied)? {
            let envelope = &entry["envelope"];
            let chunks = envelope["chunk_ids"].as_array().ok_or_else(denied)?;
            let sources = envelope["source_ids"].as_array().ok_or_else(denied)?;
            if !chunks.is_empty() || !sources.is_empty() {
                names.insert(entry["collection"].as_str().ok_or_else(denied)?.to_owned());
            }
        }
        if let Some(mark) = turn
            .completion
            .as_ref()
            .and_then(|v| v.get("certification"))
        {
            reviews.insert(mark["id"].as_i64().ok_or_else(denied)?);
        }
    }
    if !reviews.is_empty() {
        crate::certified::check_transcript(state, access, &reviews.into_iter().collect::<Vec<_>>())
            .await?;
    }
    for value in turns
        .iter()
        .filter_map(|t| t.completion.as_ref()?.get("multi_collection"))
    {
        let report =
            munarium_api_types::MultiCollectionDto::deserialize(value).map_err(|_| denied())?;
        names.extend(report.compared);
        names.extend(report.not_searched);
        for statement in report.statements {
            names.extend(statement.citations.into_iter().map(|hit| hit.collection));
        }
        for conflict in report.conflicts {
            names.insert(conflict.left.collection);
            names.insert(conflict.right.collection);
        }
    }
    if names.is_empty() {
        return Ok(());
    }
    let allowed: Vec<(i32, Vec<String>)> = sqlx::query_as(
        "SELECT access_level, compartments FROM collections
         WHERE tenant_id=$1 AND status='active' AND name=ANY($2)",
    )
    .bind(&access.tenant_id)
    .bind(names.iter().map(String::as_str).collect::<Vec<_>>())
    .fetch_all(crate::runbooks_api::pool(state)?)
    .await
    .map_err(|_| denied())?;
    if allowed.len() != names.len()
        || !allowed
            .iter()
            .all(|(level, groups)| access.permits(*level, groups))
    {
        return Err(denied());
    }
    Ok(())
}

// SPDX-License-Identifier: Apache-2.0
//! the session/turn data plane — multiturn, uid-attributed retrieval
//! over a runbook's permitted collections, with optional RAG completion.
//!
//! Access model: a session pins the runbook name@version and snapshots the
//! caller's access level and compartments at creation. Each document search
//! requires both that clearance and the current token's permission. An
//! application must still cover the snapshot on every read, close and turn.
//! A turn merges hybrid results by RRF score and keeps a ProvenanceEnvelope
//! for each collection.

use crate::error::{ApiError, CustomError};
use crate::interactions::InteractionMeta;
use crate::request_decisions::Collections;
use crate::state::AppState;
use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::response::IntoResponse;
use axum::Json;
use munarium_access::AccessCtx;
use munarium_api_conv::Convert;
use munarium_api_types as dto;
use munarium_core::retrieval::SearchParams;
use munarium_core::retrieval::SearchResult;
use munarium_core::{KernelError, Result};
use munarium_retrieval::decisions::CollectionDecision;
use munarium_store_pg::turn_decisions::TurnDecisions;
use std::sync::Arc;

type ApiResult<T> = std::result::Result<T, ApiError>;

/// Default context budget for the completion prompt (chars of merged hits)
/// when the runbook declares no `completion.contextCharBudget`. About ten
/// 1,500-char chunks — a `topK: 20` runbook should size its own.
const CONTEXT_CHAR_BUDGET: usize = munarium_limits::Limit::ContextChars.default_value() as usize;

struct CompletedTurnAnswer {
    response: dto::CompleteResponse,
    budget: u32,
    attempt: u32,
    input_tokens: u64,
    output_tokens: u64,
}

fn completion_truncated(response: &dto::CompleteResponse) -> Result<bool> {
    match response.stop_reason.as_str() {
        "max_tokens" | "length" => Ok(true),
        "stop" | "end_turn" | "stop_sequence" if !response.text.trim().is_empty() => Ok(false),
        "refusal" | "content_filter" => Err(KernelError::Provider(
            "completion refused by provider".into(),
        )),
        "tool_use" | "tool_calls" | "pause_turn" => Err(KernelError::Provider(
            "completion requires unsupported continuation".into(),
        )),
        _ => Err(KernelError::Provider(
            "completion returned empty or malformed output".into(),
        )),
    }
}

/// The gateway settles every response before this loop decides whether another
/// call is warranted. Empty text alone never authorizes a larger paid request.
async fn complete_turn_answer<F, Fut>(
    complete: F,
    prompt: &str,
    base_budget: u32,
    progress: &Option<TurnProgressTx>,
) -> Result<CompletedTurnAnswer>
where
    F: Fn(String, u32) -> Fut,
    Fut: std::future::Future<Output = Result<dto::CompleteResponse>>,
{
    let mut budget = base_budget;
    let mut input_tokens = 0u64;
    let mut output_tokens = 0u64;
    for attempt in 0..=1 {
        let mut response = complete(prompt.to_owned(), budget).await?;
        input_tokens = input_tokens
            .checked_add(response.input_tokens)
            .ok_or_else(|| KernelError::Provider("completion usage overflow".into()))?;
        output_tokens = output_tokens
            .checked_add(response.output_tokens)
            .ok_or_else(|| KernelError::Provider("completion usage overflow".into()))?;
        emit(
            progress,
            dto::TurnProgressEvent::Completion {
                attempt,
                provider: response.provider.clone(),
                model: response.model.clone(),
                input_tokens: response.input_tokens,
                output_tokens: response.output_tokens,
            },
        );
        if !completion_truncated(&response)? {
            response.text = crate::verification::narrative_answer(&response.text)?;
            return Ok(CompletedTurnAnswer {
                response,
                budget,
                attempt,
                input_tokens,
                output_tokens,
            });
        }
        if attempt == 1 {
            return Err(KernelError::Provider(
                "completion token budget exhausted after bounded retry".into(),
            ));
        }
        budget = base_budget.checked_mul(4).ok_or_else(|| {
            KernelError::InvalidInput("completion retry token ceiling exceeds u32".into())
        })?;
    }
    Err(KernelError::Provider("completion did not finish".into()))
}

// The per-turn completion ceiling lives in `max_tokens_api` since 2026-09-02
// (`MaxTokensBudgets::turn_completion`: built-in 2,048,
// `MUNARIUM_MAX_TOKENS_TURN_COMPLETION`, or the tenant's `/v1/max-tokens`
// replacement); a runbook's `completion.maxTokens` still wins. A ceiling, not
// spend — the provider bills only generated tokens. Reasoning models draw
// hidden reasoning from this same budget; the truncation-aware retry in
// `op_turn` pays one 4x re-ask when the ceiling exhausted before the visible
// answer did.

fn search_params(
    spec: &munarium_runbooks::RetrievalSpec,
    top_k_override: Option<u32>,
) -> SearchParams {
    SearchParams {
        top_k: top_k_override.map(|k| k as usize).unwrap_or(spec.top_k),
        rrf_k: spec.rrf_k,
        candidate_n: spec.candidate_n,
        query_expansion_weight: spec.query_expansion_weight,
        query_expansions: spec
            .query_expansions
            .iter()
            .map(|rule| munarium_core::retrieval::QueryExpansionRule {
                when_any: rule.when_any.clone(),
                add_terms: rule.add_terms.clone(),
            })
            .collect(),
        content_demotions: spec
            .content_demotions
            .iter()
            .map(|rule| munarium_core::retrieval::ContentDemotionRule {
                contains: rule.contains.clone(),
                lexical_multiplier: rule.lexical_multiplier,
                vector_distance_penalty: rule.vector_distance_penalty,
                match_mode: rule.match_mode.as_str().to_string(),
            })
            .collect(),
        query_lexemes: Vec::new(),
        minimum_should_match: 1,
        stop_term_fraction: 0.0,
    }
}

/// The search params for ONE collection: the base params with every
/// `contentDemotions` rule that names this collection in `exceptCollections`
/// dropped. The engine's demotion rule is collection-blind by design; the
/// runbook's collection-scoped exemption is applied here, where collection
/// names are known. Applies to the selection probe and the deep search
/// alike, so an exempt catalog collection's records count as evidence too.
fn scoped_params(
    base: &SearchParams,
    spec: &munarium_runbooks::RetrievalSpec,
    collection_name: &str,
) -> SearchParams {
    if spec
        .content_demotions
        .iter()
        .all(|rule| rule.except_collections.is_empty())
    {
        return base.clone();
    }
    let mut params = base.clone();
    params.content_demotions = spec
        .content_demotions
        .iter()
        .filter(|rule| !rule.except_collections.iter().any(|c| c == collection_name))
        .map(|rule| munarium_core::retrieval::ContentDemotionRule {
            contains: rule.contains.clone(),
            lexical_multiplier: rule.lexical_multiplier,
            vector_distance_penalty: rule.vector_distance_penalty,
            match_mode: rule.match_mode.as_str().to_string(),
        })
        .collect();
    params
}

// Substitute only template tokens, never tokens inside inserted evidence/query.
fn completion_prompt(template: &str, context: &str, query: &str) -> String {
    let mut rest = template;
    let mut rendered = String::new();
    while let Some(start) = rest.find('{') {
        rendered.push_str(&rest[..start]);
        rest = &rest[start..];
        if let Some(tail) = rest.strip_prefix("{context}") {
            rendered.push_str(context);
            rest = tail;
        } else if let Some(tail) = rest.strip_prefix("{query}") {
            rendered.push_str(query);
            rest = tail;
        } else {
            rendered.push('{');
            rest = &rest[1..];
        }
    }
    rendered.push_str(rest);
    rendered
}

fn expansion_text(
    query: &str,
    max_terms: usize,
    window: crate::model_context::Window,
) -> Result<&str> {
    let Some(room) = window.prefix_room(&model_expansion_prompt("", max_terms))? else {
        return Ok(query);
    };
    let text = &query[..query.floor_char_boundary(room)];
    if text.trim().is_empty() {
        window.check("", &model_expansion_prompt(query, max_terms), None)?;
    }
    Ok(text)
}

fn model_expansion_prompt(query: &str, max_terms: usize) -> String {
    format!(
        "Generate up to {max_terms} generic lexical variants that may occur in documents \
         relevant to the search question below. Return ONLY a JSON array of lowercase, \
         single-word strings. Supply synonyms, related action nouns/verbs, and older/common \
         wording. Do not answer the question. Do not add names, places, organizations, dates, \
         numbers, or facts that are not already in the question. Omit words already present.\n\n\
         Search question: {query}"
    )
}

/// Strict-first parser with the same fenced/prefixed-array rescue used by
/// runbook suggestions. Generated terms are deliberately constrained to
/// lowercase single lexical tokens: the model may widen wording, never add
/// answer-shaped names, dates, or phrases to candidate selection.
fn parse_model_expansion(text: &str, query: &str, max_terms: usize) -> Result<Vec<String>> {
    let parsed: Vec<String> = serde_json::from_str(text)
        .or_else(|_| {
            let start = text.find('[');
            let end = text.rfind(']');
            match (start, end) {
                (Some(start), Some(end)) if end > start => serde_json::from_str(&text[start..=end]),
                _ => serde_json::from_str("[]"),
            }
        })
        .map_err(|e| KernelError::Provider(format!("query expansion parse: {e}")))?;

    let mut seen: std::collections::HashSet<String> = query
        .split(|c: char| !c.is_alphanumeric())
        .filter(|token| !token.is_empty())
        .map(str::to_lowercase)
        .collect();
    let mut terms = Vec::new();
    for raw in parsed {
        let raw = raw.trim();
        let term = raw.to_lowercase();
        let valid = (2..=40).contains(&term.len())
            && raw == term
            && term.chars().any(|c| c.is_alphabetic())
            && term
                .chars()
                .all(|c| c.is_alphabetic() || c == '-' || c == '\'');
        if valid && seen.insert(term.clone()) {
            terms.push(term);
            if terms.len() == max_terms {
                break;
            }
        }
    }
    Ok(terms)
}

/// One paid model-expansion call's outcome: the accepted terms plus the
/// provider/model/token facts the turn reports on its `expansion` progress
/// event (a paid step must be visible to the caller, not only to the log).
struct ModelExpansion {
    shortened: bool,
    terms: Vec<String>,
    provider: String,
    model: String,
    input_tokens: u64,
    output_tokens: u64,
}

/// A turn's explicit selection applies to both lexical preparation and its
/// answer. Without an override, each task retains its runbook-owned default.
fn resolve_turn_model(
    doc: &munarium_runbooks::RunbookDoc,
    task: &str,
    req: &dto::TurnRequest,
) -> ApiResult<crate::models::ResolvedModel> {
    let override_req = req
        .model_override
        .as_ref()
        .map(|o| crate::models::ModelOverride {
            provider: o.provider.clone(),
            model: o.model.clone(),
            tier: o.tier.clone(),
        });
    if override_req.as_ref().is_some_and(|o| !o.is_empty()) && !req.complete.unwrap_or(false) {
        return Err(ApiError::Mesh(KernelError::InvalidInput(
            "model_override requires complete: true".into(),
        )));
    }
    crate::models::resolve_model(doc, task, override_req.as_ref())
}

async fn expand_query_with_model(
    state: &AppState,
    tenant: &str,
    doc: &munarium_runbooks::RunbookDoc,
    req: &dto::TurnRequest,
    spec: &munarium_runbooks::ModelQueryExpansionSpec,
) -> ApiResult<ModelExpansion> {
    let resolved = resolve_turn_model(doc, "query_expansion", req)?;
    let store = state.store_for(tenant).await?;
    // The runbook's own `maxTokens` when declared, else the tenant's
    // `query_expansion` budget (`/v1/max-tokens`).
    let budget = match spec.max_tokens {
        Some(declared) => declared,
        None => {
            state
                .max_tokens
                .effective(state, tenant)
                .await?
                .query_expansion
        }
    };
    let entry = state
        .providers
        .resolve(state, tenant, &resolved.provider_name, None)
        .await?;
    let tier = resolved
        .tier
        .as_deref()
        .map(munarium_providers::ModelTier::parse)
        .transpose()
        .map_err(KernelError::InvalidInput)?;
    let model =
        munarium_providers::resolve_complete_model(&entry.doc.spec, resolved.model.clone(), tier)?;
    let window = crate::model_context::Window::for_model(&entry.doc.spec, &model, budget);
    let question = expansion_text(&req.query, spec.max_terms, window)?;
    let response = crate::providers_api::op_complete(
        state,
        tenant,
        store.as_ref(),
        &resolved.provider_name,
        dto::CompleteRequest {
            prompt: Some(model_expansion_prompt(question, spec.max_terms)),
            system: None,
            model: resolved.model,
            tier: resolved.tier,
            provider: None,
            max_tokens: Some(budget),
            temperature: Some(0.0),
            version_id: None,
        },
    )
    .await?;
    let terms = parse_model_expansion(&response.text, &req.query, spec.max_terms)?;
    tracing::info!(
        provider = %response.provider,
        model = %response.model,
        term_count = terms.len(),
        "runbook model query expansion completed"
    );
    Ok(ModelExpansion {
        shortened: question.len() != req.query.len(),
        terms,
        provider: response.provider,
        model: response.model,
        input_tokens: response.input_tokens,
        output_tokens: response.output_tokens,
    })
}

/// Data-plane auth for the query scope — the shared `data_plane_access`
/// helper (JWT or a static token's mapped capabilities; scope + revocation
/// enforced; token-lifecycle errors promoted). Ingest uses the same helper
/// with SCOPE_INGEST, so the two planes never drift on token-lifecycle
/// enforcement.
async fn auth_query(state: &AppState, headers: &HeaderMap, uid: &str) -> ApiResult<AccessCtx> {
    crate::rest::data_plane_access(state, headers, uid, munarium_access::SCOPE_QUERY).await
}

/// The caller of a turn, with the token decided, and the first decisions.
async fn turn_decisions(
    state: &AppState,
    headers: &HeaderMap,
    uid: &str,
    session_id: &str,
) -> ApiResult<(AccessCtx, Option<TurnDecisions>)> {
    let access = crate::rest::data_plane_caller(state, headers, uid, munarium_access::SCOPE_QUERY)?;
    let decided = crate::request_decisions::turn(state, &access, session_id).await?;
    Ok((access, decided))
}

fn no_visible_collections() -> ApiError {
    ApiError::Mesh(KernelError::Forbidden(
        "no collections in this runbook are visible at your access level".into(),
    ))
}

/// The runbook's collections the given (level, compartments) may search,
/// resolved to their materialized DB rows.
async fn permitted_collections(
    state: &AppState,
    tenant: &str,
    doc: &munarium_runbooks::RunbookDoc,
    level: i32,
    compartments: &[String],
) -> Result<Vec<munarium_core::retrieval::CollectionInfo>> {
    let decided = decided_collections(state, tenant, doc, level, compartments).await?;
    Ok(decided.into_iter().map(|c| c.info).collect())
}

/// [`permitted_collections`] with the decisions about each, in one statement.
async fn decided_collections(
    state: &AppState,
    tenant: &str,
    doc: &munarium_runbooks::RunbookDoc,
    level: i32,
    compartments: &[String],
) -> Result<Vec<CollectionDecision>> {
    let retrieval = state.retrieval_for(tenant)?;
    // The probe carries the SESSION's snapshotted clearance exactly: it
    // clears only the compartments the session recorded (never all).
    let probe = AccessCtx {
        uid: String::new(),
        tenant_id: tenant.to_string(),
        level,
        compartments: compartments.to_vec(),
        all_compartments: false,
        scopes: Vec::new(),
        runbooks: None,
        mcp_sets: None,
        jti: String::new(),
    };
    let specs = doc.spec.effective_collections();
    let names: Vec<&str> = specs.iter().map(|spec| spec.name.as_str()).collect();
    // Unapplied collection: judge by the spec, but it cannot be searched (no
    // partition) — skip.
    Ok(crate::request_decisions::named(&retrieval, &names)
        .await?
        .into_iter()
        .flatten()
        .filter(|c| {
            c.info.status == "active" && probe.permits(c.info.access_level, &c.info.compartments)
        })
        .collect())
}

/// Apply runbook-owned query routing after access filtering. Matching is
/// deliberately small and deterministic: case-insensitive whole tokens, all
/// triggers required, matching routes unioned. A route never grants access;
/// inaccessible or inactive collections were already removed above.
fn route_collections(
    query: &str,
    routes: &[munarium_runbooks::CollectionRouteSpec],
    collections: Vec<munarium_core::retrieval::CollectionInfo>,
) -> Vec<munarium_core::retrieval::CollectionInfo> {
    let query_tokens: std::collections::HashSet<String> = query
        .split(|c: char| !c.is_alphanumeric())
        .filter(|token| !token.is_empty())
        .map(str::to_lowercase)
        .collect();
    let mut selected = std::collections::HashSet::new();
    let mut matched = false;
    for route in routes {
        if route
            .when_all
            .iter()
            .all(|term| query_tokens.contains(&term.trim().to_lowercase()))
        {
            matched = true;
            selected.extend(route.collections.iter().cloned());
        }
    }
    if !matched {
        return collections;
    }
    collections
        .into_iter()
        .filter(|collection| selected.contains(&collection.name))
        .collect()
}

/// Load a runbook for the session plane. A bare name resolves to the latest
/// NON-removed version; an exact name@version that was removed answers the
/// runbook-removed slug (410), and an unknown ref stays not-found.
async fn session_runbook(
    state: &AppState,
    tenant: &str,
    name_or_ref: &str,
) -> ApiResult<munarium_runbooks::RunbookDoc> {
    match crate::runbooks_api::load_runbook_with_status(state, tenant, name_or_ref, false).await {
        Ok((doc, _)) => Ok(doc),
        Err(KernelError::NotFound { .. }) => {
            // Nothing visible under that ref — distinguish removed from unknown.
            match crate::runbooks_api::load_runbook_with_status(state, tenant, name_or_ref, true)
                .await
            {
                Ok((doc, status)) if status == "removed" => Err(ApiError::Custom(
                    CustomError::runbook_removed(&doc.runbook_ref()),
                )),
                Ok((doc, _)) => Ok(doc),
                Err(e) => Err(e.into()),
            }
        }
        Err(e) => Err(e.into()),
    }
}

pub async fn op_create_session(
    state: &AppState,
    access: &AccessCtx,
    runbook_name: &str,
) -> ApiResult<dto::CreateSessionResponse> {
    let tenant = &access.tenant_id;
    let doc = session_runbook(state, tenant, runbook_name).await?;
    if !access.permits_runbook(&doc.metadata.name) {
        return Err(ApiError::Mesh(KernelError::Forbidden(format!(
            "the access token does not allow runbook '{}'",
            doc.metadata.name
        ))));
    }
    let permitted =
        permitted_collections(state, tenant, &doc, access.level, &access.compartments).await?;
    if permitted.is_empty() {
        return Err(no_visible_collections());
    }
    let session_id = format!("ses-{}", uuid::Uuid::now_v7().simple());
    sqlx::query(
        "INSERT INTO sessions
            (tenant_id, id, uid, runbook_ref, token_jti, access_level, compartments)
         VALUES ($1,$2,$3,$4,$5,$6,$7)",
    )
    .bind(tenant)
    .bind(&session_id)
    .bind(&access.uid)
    .bind(doc.runbook_ref())
    .bind((!access.jti.is_empty()).then_some(access.jti.clone()))
    .bind(access.level)
    .bind(&access.compartments)
    .execute(crate::runbooks_api::pool(state)?)
    .await
    .map_err(|e| KernelError::Storage(e.to_string()))?;
    Ok(dto::CreateSessionResponse {
        session_id,
        runbook_ref: doc.runbook_ref(),
        permitted_collections: permitted.into_iter().map(|c| c.name).collect(),
    })
}

struct SessionRow {
    uid: String,
    runbook_ref: String,
    access_level: i32,
    compartments: Vec<String>,
}

/// The runbook of a session from the decision statement, with the refusals of
/// [`session_runbook`].
fn decided_runbook(
    stored: Option<(String, String)>,
    name_or_ref: &str,
) -> ApiResult<munarium_runbooks::RunbookDoc> {
    let (yaml, status) = stored.ok_or_else(|| KernelError::NotFound {
        kind: "runbook",
        id: name_or_ref.to_string(),
    })?;
    let doc = munarium_runbooks::parse_runbook(&yaml).map_err(KernelError::InvalidInput)?;
    if status == "removed" {
        return Err(ApiError::Custom(CustomError::runbook_removed(
            &doc.runbook_ref(),
        )));
    }
    Ok(doc)
}

async fn load_session(state: &AppState, tenant: &str, session_id: &str) -> Result<SessionRow> {
    let row: Option<(String, String, i32, Vec<String>)> = sqlx::query_as(
        "SELECT uid, runbook_ref, access_level, compartments
           FROM sessions WHERE tenant_id = $1 AND id = $2",
    )
    .bind(tenant)
    .bind(session_id)
    .fetch_optional(crate::runbooks_api::pool(state)?)
    .await
    .map_err(|e| KernelError::Storage(e.to_string()))?;
    let (uid, runbook_ref, access_level, compartments) =
        row.ok_or_else(|| KernelError::NotFound {
            kind: "session",
            id: session_id.to_string(),
        })?;
    Ok(SessionRow {
        uid,
        runbook_ref,
        access_level,
        compartments,
    })
}

/// Best-effort progress sink for the streaming turn plane: op_turn sends a
/// [`dto::TurnProgressEvent`] at each stage boundary when one is attached.
/// A dropped receiver never fails the turn (send errors are ignored).
pub type TurnProgressTx = tokio::sync::mpsc::UnboundedSender<dto::TurnProgressEvent>;

fn emit(progress: &Option<TurnProgressTx>, event: dto::TurnProgressEvent) {
    if let Some(tx) = progress {
        let _ = tx.send(event);
    }
}

/// Search every collection in `infos` with at most `concurrency` searches
/// in flight (each holds one pooled connection while it runs). `on_done`
/// fires as each search completes — in completion order, so a caller can
/// stream progress from the first result — and the returned results are in
/// `infos` order, so everything downstream (evidence ranking, the merge's
/// tie-breaks) stays deterministic regardless of which shard answered
/// first. A task that fails to join (a panic in a search) surfaces as a
/// storage error rather than a silently missing collection.
/// Apply one collection's scoped knobs to the shared prepared query.
///
/// The expansion and the query VECTOR are shared; cloning is an Arc refcount
/// bump, not a copy. Only what `scoped_params` actually varies per collection
/// is overridden -- today that is contentDemotions, via the runbook's
/// exceptCollections exemption. The knobs are re-read from the per-collection
/// params too, so a future field that starts varying is carried rather than
/// silently ignored.
///
/// One function, used by the fan-out AND by the shadow submit, so the
/// candidate provably searches the same prepared variant the reference did --
/// two copies of this adjustment would be two ways for them to diverge.
fn scoped_prepared(
    prepared: &munarium_core::retrieval::PreparedSearchQuery,
    params: &SearchParams,
) -> munarium_core::retrieval::PreparedSearchQuery {
    let mut prepared = prepared.clone();
    if let Some(plan) = prepared.lexical.as_mut() {
        plan.demotions = params.content_demotions.clone();
    }
    prepared.lexical_candidates = params.candidate_n;
    prepared.vector_candidates = params.candidate_n;
    prepared.top_k = params.top_k;
    prepared.rrf_k = params.rrf_k;
    prepared
}

/// ClearView C1: the errors that make one member of an explicit-policy read
/// UNAVAILABLE instead of failing the read, with their content-free reasons.
///
/// Deliberately narrow. Authorization and policy refusals (forbidden,
/// unauthenticated, `source-denied`), invalid input and provider errors are
/// never converted into a gap: they fail the turn exactly as in v1.4, so a
/// coverage report can never stand in for an access decision.
fn member_unavailable_reason(error: &KernelError) -> Option<&'static str> {
    match error {
        KernelError::NotFound { .. } => Some("no_active_index"),
        KernelError::DatastoreUnavailable(_) => Some("engine_unavailable"),
        KernelError::Storage(_) => Some("search_failed"),
        // ClearView I1: an enrolled member whose required inference stage
        // could not run is unavailable to an explicit-policy read; it never
        // contributes an unapproved fallback.
        e if munarium_core::inference::refusal_detail(e).is_some() => Some("inference_unavailable"),
        _ => None,
    }
}

/// The optional `outcome`/`reason` of a `probe`/`retrieval` progress event.
/// Both stay `None` without an explicit policy, so a v1.4 event is
/// byte-identical.
fn event_outcome(
    policy: Option<dto::CollectionAvailabilityDto>,
    result: &Result<SearchResult>,
) -> (Option<String>, Option<String>) {
    if policy.is_none() {
        return (None, None);
    }
    match result {
        Ok(result) if result.hits.is_empty() => (Some("empty".into()), None),
        Ok(_) => (Some("complete".into()), None),
        Err(error) => match member_unavailable_reason(error) {
            Some(reason) => (Some("unavailable".into()), Some(reason.into())),
            None => (None, None),
        },
    }
}

fn member_searched(name: &str, stage: &str, hits: usize) -> dto::CollectionOutcomeDto {
    dto::CollectionOutcomeDto {
        collection: name.to_string(),
        layer: None,
        stage: stage.to_string(),
        outcome: if hits == 0 { "empty" } else { "complete" }.to_string(),
        hits: Some(u32::try_from(hits).unwrap_or(u32::MAX)),
        reason: None,
    }
}

fn member_missing(name: &str, stage: &str, reason: &str) -> dto::CollectionOutcomeDto {
    dto::CollectionOutcomeDto {
        collection: name.to_string(),
        layer: None,
        stage: stage.to_string(),
        outcome: "unavailable".to_string(),
        hits: None,
        reason: Some(reason.to_string()),
    }
}

/// `require`: refuse as soon as a visible member is known to be unavailable,
/// before query expansion or a completion can spend on a read that cannot
/// stand.
fn refuse_if_required(
    policy: Option<dto::CollectionAvailabilityDto>,
    members: &std::collections::HashMap<String, dto::CollectionOutcomeDto>,
    order: &[String],
) -> ApiResult<()> {
    if policy != Some(dto::CollectionAvailabilityDto::Require) {
        return Ok(());
    }
    for name in order {
        if let Some(member) = members.get(name).filter(|m| m.outcome == "unavailable") {
            return Err(ApiError::Custom(
                CustomError::required_collection_unavailable(
                    &member.collection,
                    member.reason.as_deref().unwrap_or("unavailable"),
                ),
            ));
        }
    }
    Ok(())
}

/// Coverage for a turn that selected a policy (C1). `withheld_claims` lists
/// the claims a missing member would be needed to support.
pub(crate) fn coverage(
    policy: dto::CollectionAvailabilityDto,
    members: Vec<dto::CollectionOutcomeDto>,
) -> dto::TurnCoverageDto {
    let complete = members.iter().all(|m| m.outcome != "unavailable");
    dto::TurnCoverageDto {
        policy,
        complete,
        members,
        withheld_claims: if complete {
            Vec::new()
        } else {
            vec!["absence".into(), "exhaustive_coverage".into()]
        },
    }
}

// A reporting turn may discover a partial read after paid retrieval.
// Reserve the mandatory warning in the initial fit, even if there will
// be no room to list member names alongside it.
const PARTIAL_NOTICE: &str = "\n[coverage notice] Partial read. Do not claim absence or exhaustive coverage. Say the answer is partial.\n";

/// The coverage notice appended to a completion's context when a member is
/// unavailable. It names only members the session can see, carries no
/// content, and states the claims the answer must not make.
pub(crate) fn coverage_notice(coverage: &dto::TurnCoverageDto) -> Option<String> {
    if coverage.complete {
        return None;
    }
    let mut missing: Vec<&str> = coverage
        .members
        .iter()
        .filter(|m| m.outcome == "unavailable")
        .map(|m| m.collection.as_str())
        .collect();
    missing.sort_unstable();
    missing.dedup();
    Some(format!(
        "\n[coverage notice] These collections in this read were unavailable and \
         contributed no evidence: {}. Do not state that anything is absent, and do \
         not claim the evidence is complete or exhaustive, across this read. Answer \
         only from the evidence above, and say that the answer is partial.\n",
        missing.join(", ")
    ))
}

/// What a fan-out knows about its collections.
struct Decided<'a> {
    scope: (&'a AppState, &'a str),
    /// As read earlier in this request, with no wait for a model or an
    /// endpoint and no search since. Otherwise the fan-out reads them.
    before: Option<&'a Collections>,
}

#[allow(clippy::too_many_arguments)]
async fn search_collections_bounded(
    retrieval: &munarium_retrieval::Retrieval,
    read: &munarium_retrieval::inference::FanOutRead,
    infos: &[munarium_core::retrieval::CollectionInfo],
    prepared: &munarium_core::retrieval::PreparedSearchQuery,
    filter: Option<&munarium_retrieval::inference::DocumentFilter>,
    params_for: &(dyn Fn(&munarium_core::retrieval::CollectionInfo) -> SearchParams + Sync),
    concurrency: usize,
    decided: Decided<'_>,
    mut on_done: impl FnMut(&munarium_core::retrieval::CollectionInfo, &Result<SearchResult>) + Send,
) -> Result<Vec<(Result<SearchResult>, std::time::Duration)>> {
    // IR-3: one query embedding per compatible group of enrolled members,
    // before the fan-out. A read with no enrolled member does nothing here.
    let scoped: Vec<_> = infos
        .iter()
        .map(|info| scoped_prepared(prepared, &params_for(info)))
        .collect();
    let members: Vec<_> = infos
        .iter()
        .zip(&scoped)
        .map(|(info, p)| (info.id.as_str(), None, p))
        .collect();
    // If a read of the decisions fails, each search reads its own and reports
    // the failure for its collection.
    let ids: Vec<&str> = infos.iter().map(|info| info.id.as_str()).collect();
    let now = || async { Collections::read(retrieval, &ids).await.ok() };
    let (state, tenant) = decided.scope;
    let mut fresh = match decided.before {
        Some(_) => None,
        None => now().await,
    };
    let planned = match decided.before.or(fresh.as_ref()) {
        Some(decided) => decided.plans(state, tenant, retrieval),
        None => retrieval.clone(),
    };
    let mut before = decided.before;
    if planned.prepare_fan_out(read, &members).await {
        before = None;
        fresh = now().await;
    }
    let decided = before.or(fresh.as_ref());
    let semaphore = Arc::new(tokio::sync::Semaphore::new(concurrency.max(1)));
    let mut tasks = tokio::task::JoinSet::new();
    for ((position, info), prepared) in infos.iter().enumerate().zip(scoped) {
        let retrieval = planned.clone();
        let read = read.clone();
        let filter = filter.cloned();
        let collection_id = info.id.clone();
        let index = decided.and_then(|d| d.index(&collection_id));
        let semaphore = semaphore.clone();
        tasks.spawn(munarium_providers::request_context::inherit(async move {
            let _permit = semaphore.acquire_owned().await;
            // Timed per collection so shadow comparisons can report the
            // reference's real latency rather than a fan-out average.
            let started = std::time::Instant::now();
            let (id, filter) = (&collection_id, filter.as_ref());
            let result = match &index {
                Some(index) => {
                    retrieval
                        .search_decided(id, &prepared, None, Some(&read), index, filter)
                        .await
                }
                None => {
                    retrieval
                        .search_documents(id, &prepared, None, Some(&read), filter)
                        .await
                }
            };
            (position, result.map(|(r, _)| r), started.elapsed())
        }));
    }
    let mut slots: Vec<Option<(Result<SearchResult>, std::time::Duration)>> =
        (0..infos.len()).map(|_| None).collect();
    while let Some(joined) = tasks.join_next().await {
        let (index, result, elapsed) = joined.map_err(|error| {
            KernelError::Storage(format!("collection search task failed: {error}"))
        })?;
        on_done(&infos[index], &result);
        slots[index] = Some((result, elapsed));
    }
    // Every spawned search is joined above; a slot left empty would be a lost
    // task, reported as the storage error a failed task already is.
    slots
        .into_iter()
        .map(|slot| {
            slot.ok_or_else(|| {
                KernelError::Storage("a collection search task did not report".into())
            })
        })
        .collect()
}

/// The document layer, exactly as turns have always executed it.
///
/// Lifted out of `op_turn` unchanged so that the evidence hierarchy's
/// document provider and the legacy no-profile path run the *same code* rather
/// than two implementations that are supposed to agree. Route selection, model
/// query expansion, weighted fusion and the progress events are all still here,
/// in their original order.
#[derive(Default)]
pub(crate) struct DocumentRetrieval {
    pub shortened_stages: Vec<String>,
    pub merged: Vec<(String, munarium_core::retrieval::SearchHit)>,
    pub hits: Vec<dto::TurnHitDto>,
    pub envelopes: Vec<dto::CollectionEnvelopeDto>,
    pub searched: Vec<String>,
    pub skipped: Vec<String>,
    /// Per-member outcomes (C1). Empty unless the turn selected a
    /// `collection_availability` policy.
    pub members: Vec<dto::CollectionOutcomeDto>,
    /// Enrolled members' inference stage receipts (IR-3), each naming its
    /// collection. Empty when no member is enrolled.
    pub stages: Vec<dto::SearchStageDto>,
}

// In the pair predicate each operand appears n-1 times. PostgreSQL limits
// the operand strings to less than 1 MiB. Replace two enclosing quotes
// with one terminator, counting any escapes conservatively. Ranking still
// sees all the lexical input.
fn fit_candidate_pairs(params: &mut SearchParams) -> bool {
    if params.minimum_should_match >= 2 {
        let mut bytes = 0;
        for (i, term) in params.query_lexemes.iter().enumerate() {
            bytes += term.len().saturating_sub(1);
            if bytes * i >= 1 << 20 {
                params.query_lexemes.truncate(i);
                return true;
            }
        }
    }
    false
}

pub(crate) async fn retrieve_documents(
    state: &AppState,
    tenant: &str,
    doc: &munarium_runbooks::RunbookDoc,
    permitted: Vec<munarium_core::retrieval::CollectionInfo>,
    req: &dto::TurnRequest,
    progress: &Option<TurnProgressTx>,
    caller: &str,
    decided: Option<Vec<CollectionDecision>>,
) -> ApiResult<DocumentRetrieval> {
    let filter = crate::metadata_filter::parse(
        req.filter.as_ref(),
        crate::metadata_filter::Scope::Documents,
    )?;
    let retrieval_spec = doc.spec.retrieval.clone().unwrap_or_default();
    let permitted = route_collections(&req.query, &retrieval_spec.collection_routes, permitted);
    // C1. `None` is the v1.4 path, and every C1 branch below is conditional
    // on it, so an omitted policy cannot change what this function returns.
    let policy = req.collection_availability;
    let read_order: Vec<String> = permitted.iter().map(|info| info.name.clone()).collect();
    let mut members: std::collections::HashMap<String, dto::CollectionOutcomeDto> =
        std::collections::HashMap::new();
    let retrieval = state.retrieval_for(tenant)?.with_caller(caller);
    let decided = match decided {
        Some(decided) => Collections::new(decided),
        None => {
            let ids: Vec<&str> = permitted.iter().map(|info| info.id.as_str()).collect();
            Collections::read(&retrieval, &ids).await?
        }
    };
    for info in &permitted {
        // One that is gone is refused below, with its vocabulary.
        if let Ok(collection) = decided.get(&info.id) {
            collection.index.assert_scope_readable()?;
        }
    }
    let mut expansion_shortened = false;
    let mut pairs_shortened = false;
    let final_top_k = req
        .top_k
        .map(|value| value as usize)
        .unwrap_or(retrieval_spec.top_k);

    // Optional generic two-stage candidate selection. Probe every permitted
    // collection with the ORIGINAL query and a bounded pool, rank the
    // collections by the evidence those pools carry (the query's own
    // phrases, then term density, then vector distance — see
    // `select_collection_indices`), and run the full expanded search only
    // over the strongest. No collection names or query vocabulary are
    // compiled into this path.
    // One multi-collection read: its members' plans, shared query vectors
    // and stage receipts (IR-3). Inert when no member is enrolled.
    let read = munarium_retrieval::inference::FanOutRead::default();
    let name_to_id: std::collections::HashMap<String, String> = permitted
        .iter()
        .map(|info| (info.name.clone(), info.id.clone()))
        .collect();
    // Number-form normalization (2026-08-30, §13.5 entry 25; the tuning
    // study's class A). A question writing `4,436,097` cannot reach a corpus
    // writing `US4436097`: the parser makes one token of the doc form and
    // three of the query's, and every leg — lexical, the bag-of-words
    // vector, model expansion (which forbids numbers) — runs on those
    // tokens. Deterministically, with no vocabulary in the engine: the
    // query's identifier-shaped numbers contribute their joined digit forms,
    // plus the letter-prefixed forms the PERMITTED collections' own indexes
    // hold for those digits. The forms are appended to the query used for
    // the selection probe and the deep lexical/vector search — never to
    // routing, never to the question the completion prompt shows. A query
    // with no such number takes the existing path with no extra round trip.
    let number_digits = munarium_retrieval::number_query_digits(&req.query);
    let effective_query = if number_digits.is_empty() {
        req.query.clone()
    } else {
        let corpus_forms = retrieval
            .number_form_lexemes(&permitted, &number_digits)
            .await?;
        let mut extra: Vec<String> = number_digits;
        extra.extend(corpus_forms);
        let lower = req.query.to_lowercase();
        extra.retain(|t| !lower.contains(&t.to_lowercase()));
        extra.dedup();
        extra.truncate(8);
        if extra.is_empty() {
            req.query.clone()
        } else {
            format!("{} {}", req.query, extra.join(" "))
        }
    };
    // Only permitted collections contribute vocabulary. Both the selection
    // probe and deep search use this formulation, on either retrieval engine.
    let mut expansion = crate::vocabulary_api::Expansion::new(&effective_query);
    let mut vocabulary_rules = Vec::new();
    for collection in &permitted {
        let decided = decided.get(&collection.id)?;
        vocabulary_rules.extend(expansion.decided_rules(state, tenant, decided).await?.1);
    }
    let effective_query = munarium_retrieval::expand_query(&effective_query, &vocabulary_rules);
    let mut skipped = Vec::new();
    // Collection name → 1-based evidence rank from the selection probe; the
    // merge's optional collection-evidence leg reads it (empty = no leg).
    let mut collection_rank: std::collections::HashMap<String, usize> =
        std::collections::HashMap::new();
    // Probe pools of the collections NOT chosen for the deep search. They
    // were retrieved already (original query, serving policy applied) and
    // stay in the global merge: selection decides where the deep, expanded
    // search is spent, never what a turn may cite. Measured 2026-08-25 —
    // excluding them dropped the 1773 newspaper pages that report the tea's
    // destruction (the papers never say "tea party"; the narratives do).
    let mut unselected_pools: Vec<munarium_core::retrieval::CollectionSearchResult> = Vec::new();
    let selected = if let Some(selection) = &retrieval_spec.collection_selection {
        // The probe returns its WHOLE fused pool: the evidence function reads
        // every hit's raw leg scores and text. Truncating it to a few fused
        // hits would hand the ranking one or two lexical hits chosen by the
        // RRF rank-tie order (rank-1 of each leg scores the same), not the
        // pool's strongest evidence.
        let probe_top_k = u32::try_from(selection.probe_candidate_n.max(1)).unwrap_or(u32::MAX);
        let mut probe_params = search_params(&retrieval_spec, Some(probe_top_k));
        probe_params.candidate_n = selection.probe_candidate_n;
        probe_params.query_expansions.clear();
        probe_params.query_expansion_weight = 0.0;
        // One normalization round trip per query formulation, shared by every
        // probe; each collection derives its own candidate predicate from it.
        probe_params.query_lexemes = retrieval.query_lexemes(&effective_query).await?;
        probe_params.minimum_should_match = retrieval_spec.minimum_should_match;
        pairs_shortened |= fit_candidate_pairs(&mut probe_params);
        probe_params.stop_term_fraction = retrieval_spec.stop_term_fraction;
        // Bounded fan-out; a `probe` event streams per collection as it
        // completes so the response carries bytes from the first result.
        // Prepared once for the whole probe fan-out: N collections, one
        // embedding. The probe deliberately clears the expansion rules and
        // sets the weight to 0, so this is the ORIGINAL query's vector -- which
        // is the point of a probe, and why it cannot share the deep search's.
        let probe_prepared = retrieval.prepare_query(&effective_query, &probe_params);
        let probe_results = search_collections_bounded(
            &retrieval,
            &read,
            &permitted,
            &probe_prepared,
            filter.documents.as_ref(),
            &|info| scoped_params(&probe_params, &retrieval_spec, &info.name),
            retrieval_spec.search_concurrency,
            Decided {
                scope: (state, tenant),
                before: Some(&decided),
            },
            |info, result| {
                let (hits, skipped) = match result {
                    Ok(result) => (result.hits.len() as u32, false),
                    Err(KernelError::NotFound { .. }) => (0, true),
                    Err(_) => (0, false),
                };
                let (outcome, reason) = event_outcome(policy, result);
                emit(
                    progress,
                    dto::TurnProgressEvent::Probe {
                        collection: info.name.clone(),
                        hits,
                        skipped,
                        outcome,
                        reason,
                    },
                );
            },
        )
        .await?;
        let mut probes = Vec::new();
        for (info, (result, _elapsed)) in permitted.iter().zip(probe_results) {
            match result {
                Ok(result) => probes.push(munarium_core::retrieval::CollectionSearchResult {
                    collection_id: info.id.clone(),
                    collection_name: info.name.clone(),
                    result,
                }),
                Err(KernelError::NotFound { .. }) => {
                    skipped.push(info.name.clone());
                    if policy.is_some() {
                        members.insert(
                            info.name.clone(),
                            member_missing(&info.name, "probe", "no_active_index"),
                        );
                    }
                }
                Err(error) => match policy.and(member_unavailable_reason(&error)) {
                    Some(reason) => {
                        members.insert(
                            info.name.clone(),
                            member_missing(&info.name, "probe", reason),
                        );
                    }
                    None => return Err(error.into()),
                },
            }
        }
        refuse_if_required(policy, &members, &read_order)?;
        // Rank EVERY probed collection (the merge's evidence leg reads all
        // ranks); the strongest `max_collections` get the deep search.
        let ranked = munarium_retrieval::select_collection_indices(
            &probes,
            probes.len(),
            &effective_query,
            selection.phrase_boost,
        );
        for (position, &index) in ranked.iter().enumerate() {
            collection_rank.insert(probes[index].collection_name.clone(), position + 1);
        }
        let selected_ids: std::collections::HashSet<String> = ranked
            .iter()
            .take(selection.max_collections)
            .map(|&index| probes[index].collection_id.clone())
            .collect();
        let narrowed: Vec<_> = permitted
            .iter()
            .filter(|info| selected_ids.contains(&info.id))
            .cloned()
            .collect();
        let probed = probes.len() as u32;
        unselected_pools = probes
            .into_iter()
            .filter(|probe| !selected_ids.contains(&probe.collection_id))
            .collect();
        // An all-empty probe is not evidence that no collection can answer;
        // preserve the prior all-permitted behavior as the safe fallback
        // (and drop the empty probe pools so nothing is merged twice).
        let chosen = if narrowed.is_empty() {
            unselected_pools.clear();
            // Under an explicit policy a member already found unavailable
            // is not searched again; v1.4 keeps the whole permitted list.
            permitted
                .iter()
                .filter(|info| policy.is_none() || !members.contains_key(&info.name))
                .cloned()
                .collect()
        } else {
            narrowed
        };
        if policy.is_some() {
            for pool in &unselected_pools {
                members.insert(
                    pool.collection_name.clone(),
                    member_searched(&pool.collection_name, "probe", pool.result.hits.len()),
                );
            }
        }
        emit(
            progress,
            dto::TurnProgressEvent::Selection {
                probed,
                selected: chosen.len() as u32,
                collections: chosen.iter().map(|info| info.name.clone()).collect(),
            },
        );
        chosen
    } else {
        permitted
    };

    let mut params = search_params(&retrieval_spec, req.top_k);
    if let Some(selection) = &retrieval_spec.collection_selection {
        params.top_k = params.top_k.max(selection.candidate_pool_per_collection);
    }
    if let Some(expansion) = &retrieval_spec.model_query_expansion {
        match expand_query_with_model(state, tenant, doc, req, expansion).await {
            Ok(result) => {
                expansion_shortened = result.shortened;
                emit(
                    progress,
                    dto::TurnProgressEvent::Expansion {
                        provider: result.provider,
                        model: result.model,
                        terms: result.terms.clone(),
                        input_tokens: result.input_tokens,
                        output_tokens: result.output_tokens,
                    },
                );
                if !result.terms.is_empty() {
                    // The generated variants apply to THIS query
                    // unconditionally; the rule's trigger is the query's own
                    // tokens so `expand_query`'s whole-token gate is a no-op.
                    let triggers: Vec<String> = req
                        .query
                        .split(|c: char| !c.is_alphanumeric())
                        .filter(|token| !token.is_empty())
                        .map(str::to_lowercase)
                        .collect();
                    params
                        .query_expansions
                        .push(munarium_core::retrieval::QueryExpansionRule {
                            when_any: triggers,
                            add_terms: result.terms,
                        });
                }
            }
            Err(error) if !expansion.required => {
                let code = match &error {
                    ApiError::Mesh(e) => crate::error::problem_slug(e),
                    ApiError::Custom(e) => e.slug,
                };
                tracing::warn!(
                    event.name = crate::logging::EXPANSION,
                    error.code = code,
                    "optional model query expansion unavailable; using original query"
                );
            }
            Err(error) => return Err(error),
        }
    }

    // The deep search normalizes the EXPANDED query so the generated variants
    // count toward the two-term requirement; each selected collection then
    // drops its own stop terms and builds its candidate predicate.
    let lexical_query =
        munarium_retrieval::expand_query(&effective_query, &params.query_expansions);
    params.query_lexemes = retrieval.query_lexemes(&lexical_query).await?;
    params.minimum_should_match = retrieval_spec.minimum_should_match;
    pairs_shortened |= fit_candidate_pairs(&mut params);
    params.stop_term_fraction = retrieval_spec.stop_term_fraction;

    // Full per-collection search; collections without an active index are
    // skipped and reported (never silently).
    // Prepared again, not reused: the deep search carries the model-generated
    // expansion rules the probe did not have, so its expanded query -- and
    // therefore its vector -- is a different query formulation.
    let deep_prepared = retrieval.prepare_query(&effective_query, &params);
    let deep_results = search_collections_bounded(
        &retrieval,
        &read,
        &selected,
        &deep_prepared,
        filter.documents.as_ref(),
        &|info| scoped_params(&params, &retrieval_spec, &info.name),
        retrieval_spec.search_concurrency,
        Decided {
            scope: (state, tenant),
            before: (retrieval_spec.collection_selection.is_none()
                && retrieval_spec.model_query_expansion.is_none())
            .then_some(&decided),
        },
        |info, result| {
            let (hits, skipped) = match result {
                Ok(result) => (result.hits.len() as u32, false),
                Err(KernelError::NotFound { .. }) => (0, true),
                Err(_) => (0, false),
            };
            let (outcome, reason) = event_outcome(policy, result);
            emit(
                progress,
                dto::TurnProgressEvent::Retrieval {
                    collection: info.name.clone(),
                    hits,
                    skipped,
                    outcome,
                    reason,
                },
            );
        },
    )
    .await?;
    let mut results = Vec::new();
    for (info, (result, elapsed)) in selected.iter().zip(deep_results) {
        match result {
            Ok(result) => {
                // Shadow mode: consider comparing this collection's answer
                // against the datastore candidate. `submit` never waits, and
                // in every other mode `shadow_plane()` is None so this line
                // costs one branch. The candidate gets the SAME per-collection
                // prepared variant the reference searched with, rebuilt
                // through the one shared `scoped_prepared`.
                if let Some(plane) = state.shadow_plane().filter(|_| req.filter.is_none()) {
                    if let Some(pool) = state.pg_pool() {
                        let scoped = std::sync::Arc::new(scoped_prepared(
                            &deep_prepared,
                            &scoped_params(&params, &retrieval_spec, &info.name),
                        ));
                        plane.submit(
                            pool.clone(),
                            tenant,
                            &effective_query,
                            &scoped,
                            &result,
                            munarium_retrieval::shadow::PhaseLatency {
                                total_ms: elapsed.as_secs_f64() * 1000.0,
                                ..Default::default()
                            },
                        );
                    }
                }
                if policy.is_some() {
                    members.insert(
                        info.name.clone(),
                        member_searched(&info.name, "search", result.hits.len()),
                    );
                }
                results.push(munarium_core::retrieval::CollectionSearchResult {
                    collection_id: info.id.clone(),
                    collection_name: info.name.clone(),
                    result,
                })
            }
            Err(KernelError::NotFound { .. }) => {
                if !skipped.contains(&info.name) {
                    skipped.push(info.name.clone());
                }
                if policy.is_some() {
                    members.insert(
                        info.name.clone(),
                        member_missing(&info.name, "search", "no_active_index"),
                    );
                }
            }
            Err(e) => match policy.and(member_unavailable_reason(&e)) {
                Some(reason) => {
                    members.insert(
                        info.name.clone(),
                        member_missing(&info.name, "search", reason),
                    );
                }
                None => return Err(e.into()),
            },
        }
    }
    refuse_if_required(policy, &members, &read_order)?;
    // The collections that did not get the deep search still contribute
    // their probe pools (original query, serving policy applied) — see the
    // note at `unselected_pools`. They are reported as searched, with their
    // envelopes, because they were.
    let probe_collections: std::collections::HashSet<String> = unselected_pools
        .iter()
        .map(|pool| pool.collection_name.clone())
        .collect();
    results.extend(unselected_pools);

    // Weighted global fusion: the runbook's `retrieval.fusion` leg weights
    // (defaults reproduce the unweighted merge) plus the collection-evidence
    // leg fed by the selection ranking above; the probe pools are ranked as
    // their own stratum (original-query scores are not comparable with the
    // expanded search's).
    let fusion = retrieval_spec.fusion.clone().unwrap_or_default();
    let merge_weights = munarium_core::retrieval::MergeWeights {
        lexical: fusion.lexical_weight,
        vector: fusion.vector_weight,
        collection_evidence: fusion.collection_evidence_weight,
        collection_rank,
        probe_collections,
        probe_weight: fusion.unselected_pool_weight,
    };
    let mut merged = munarium_retrieval::merge_hits_weighted(
        &results,
        final_top_k,
        params.rrf_k,
        &merge_weights,
    );
    // IR-3: rerank enrolled members in groups, each only within the fused
    // positions it holds. A refused (`require`) group refuses the turn, or,
    // under an explicit availability policy, withdraws its members' evidence
    // and reports them unavailable (C1); it never serves an unapproved order.
    let refused = retrieval
        .rerank_merged(&read, &deep_prepared, &mut merged, &|name: &String| {
            name_to_id.get(name).cloned()
        })
        .await;
    let mut withdrawn: std::collections::HashSet<String> = std::collections::HashSet::new();
    for group in refused {
        if policy.is_none() {
            return Err(group.error.into());
        }
        for id in &group.collections {
            if let Some((name, _)) = name_to_id.iter().find(|(_, v)| *v == id) {
                withdrawn.insert(name.clone());
                members.insert(
                    name.clone(),
                    member_missing(name, "search", "inference_unavailable"),
                );
            }
        }
    }
    if !withdrawn.is_empty() {
        merged.retain(|(name, _)| !withdrawn.contains(name));
        results.retain(|r| !withdrawn.contains(&r.collection_name));
        refuse_if_required(policy, &members, &read_order)?;
    }
    emit(
        progress,
        dto::TurnProgressEvent::Merge {
            hits: merged.len() as u32,
        },
    );
    let hits: Vec<dto::TurnHitDto> = merged
        .iter()
        .map(|(collection, h)| dto::TurnHitDto {
            collection: collection.clone(),
            chunk_id: h.chunk_id.clone(),
            source_id: h.source_id.clone(),
            source_path: h.source_path.clone(),
            source_content_hash: h.source_content_hash.clone(),
            text: h.text.clone(),
            score: h.score,
        })
        .collect();
    let envelopes: Vec<dto::CollectionEnvelopeDto> = results
        .iter()
        .map(|r| dto::CollectionEnvelopeDto {
            filter: req.filter.clone(),
            documents_without_metadata_left_out: req.filter.as_ref().map(|_| true),
            collection: r.collection_name.clone(),
            envelope: r.result.envelope.clone().convert(),
        })
        .collect();
    let searched: Vec<String> = results.iter().map(|r| r.collection_name.clone()).collect();
    // Visible members only, in the read's order. A hidden collection never
    // reached this function. Both clearances were checked before fan-out.
    let members = read_order
        .iter()
        .filter_map(|name| members.remove(name))
        .collect();
    let receipts = read.receipts();
    let mut shortened_stages = crate::model_context::shortened_stages(
        crate::model_context::lexical_shortened(&lexical_query),
        &receipts,
    );
    if expansion_shortened {
        shortened_stages.push("query_expansion".into());
    }
    if pairs_shortened {
        shortened_stages.push("lexical_pairs".into());
    }
    let stages = receipts
        .iter()
        .map(|receipt| {
            let mut stage = crate::rest::stage_dto(receipt);
            // Turns name collections, as `collections_searched` does.
            stage.collection = receipt.collection.as_ref().map(|id| {
                name_to_id
                    .iter()
                    .find(|(_, v)| *v == id)
                    .map_or_else(|| id.clone(), |(name, _)| name.clone())
            });
            stage
        })
        .collect();
    Ok(DocumentRetrieval {
        shortened_stages,
        merged,
        hits,
        envelopes,
        searched,
        skipped,
        members,
        stages,
    })
}

/// The turn without its C1 coverage: the v1.4 shape, kept for the tests that
/// exercise the legacy pipeline directly. Every transport calls
/// [`op_turn_covered`].
#[cfg(test)]
pub async fn op_turn(
    state: &AppState,
    access: &AccessCtx,
    session_id: &str,
    req: dto::TurnRequest,
    progress: Option<TurnProgressTx>,
) -> ApiResult<(dto::TurnResponse, InteractionMeta)> {
    let decided = crate::request_decisions::turn(state, access, session_id).await?;
    op_turn_covered(state, access, session_id, decided, req, progress)
        .await
        .map(|(response, meta)| (response.turn, meta))
}

/// An application session's snapshot may be narrower than its current grant,
/// never wider. The data-plane guard has already checked the presented grant
/// against the current registration on this replica's database connection.
pub(crate) fn require_snapshot(
    access: &AccessCtx,
    level: i32,
    compartments: &[String],
    runbook: &str,
) -> Result<()> {
    if crate::applications::is_application_token(&access.jti)
        && (!access.permits(level, compartments)
            || !access.permits_runbook(runbook.split('@').next().unwrap_or_default()))
    {
        return Err(KernelError::Forbidden(
            "session exceeds current application clearance".into(),
        ));
    }
    Ok(())
}

/// The turn with its C1 coverage. `coverage` is `None` unless the request
/// selected a `collection_availability` policy.
pub async fn op_turn_covered(
    state: &AppState,
    access: &AccessCtx,
    session_id: &str,
    decided: Option<TurnDecisions>,
    req: dto::TurnRequest,
    progress: Option<TurnProgressTx>,
) -> ApiResult<(dto::CoveredTurnResponse, InteractionMeta)> {
    let tenant = &access.tenant_id;
    let decided = match decided {
        Some(decided) => decided,
        None => {
            // Only a Server without PostgreSQL reads nothing. This refuses.
            crate::runbooks_api::pool(state)?;
            return Err(KernelError::Storage("the turn was not read".into()).into());
        }
    };
    let session = decided.session.ok_or_else(|| KernelError::NotFound {
        kind: "session",
        id: session_id.to_string(),
    })?;
    if session.uid != access.uid {
        return Err(ApiError::Mesh(KernelError::Forbidden(
            "session belongs to a different uid".into(),
        )));
    }
    require_snapshot(
        access,
        session.access_level,
        &session.compartments,
        &session.runbook_ref,
    )?;
    if session.state != "open" {
        // Typed refusal (2026-08-17): clients read the slug + state
        // extension, never the message text (errors.md discipline).
        return Err(ApiError::Custom(
            crate::error::CustomError::session_not_open(&session.state),
        ));
    }
    if req.query.trim().is_empty() {
        return Err(ApiError::Mesh(KernelError::InvalidInput(
            "query is required".into(),
        )));
    }
    let doc = decided_runbook(decided.runbook, &session.runbook_ref)?;
    let multi = doc
        .spec
        .completion
        .as_ref()
        .is_some_and(|c| c.multi_collection);
    if multi
        && (!access.permits(session.access_level, &session.compartments)
            || !access.permits_runbook(&doc.metadata.name))
    {
        return Err(crate::multi_collection::denied().into());
    }
    // Apply both clearances before scope checks, certified reuse and routing.
    // Dropped collections must never reach progress or coverage reporting.
    let mut collections = decided_collections(
        state,
        tenant,
        &doc,
        session.access_level,
        &session.compartments,
    )
    .await?;

    if !collections.is_empty() {
        collections.retain(|c| access.permits(c.info.access_level, &c.info.compartments));
        if collections.is_empty() {
            return Err(no_visible_collections());
        }
    }
    let permitted: Vec<_> = collections.iter().map(|c| c.info.clone()).collect();
    if decided.session_denied {
        return Err(munarium_store_pg::source_retention::denied().into());
    }

    // Reject invalid or disallowed selections before retrieval can spend on
    // query expansion, including when expansion is optional.
    if req.model_override.is_some() {
        resolve_turn_model(&doc, "completion", &req)?;
        if doc
            .spec
            .retrieval
            .as_ref()
            .is_some_and(|r| r.model_query_expansion.is_some())
        {
            resolve_turn_model(&doc, "query_expansion", &req)?;
        }
    }

    if multi && permitted.is_empty() {
        return Err(crate::multi_collection::denied().into());
    }
    for collection in &collections {
        collection.index.assert_scope_readable()?;
    }
    let support_mode = doc
        .spec
        .completion
        .as_ref()
        .and_then(|c| c.statement_support)
        .unwrap_or_default();
    let checked_collections = if req.complete.unwrap_or(false)
        && (multi || support_mode != munarium_runbooks::StatementSupport::Off)
    {
        if !access.permits(session.access_level, &session.compartments)
            || !access.permits_runbook(&doc.metadata.name)
        {
            return Err(KernelError::Forbidden("session access required".into()).into());
        }
        Some(
            permitted
                .iter()
                .map(|c| (c.name.clone(), c.id.clone()))
                .collect(),
        )
    } else {
        None
    };
    // The branch. A turn with no profile — no `research_profile` on
    // the request and no `defaultResearchProfile` on the runbook — takes the
    // identical call it always took, so its retrieval, its response bytes and
    // its SSE sequence are unchanged by construction rather than by testing.
    let profile =
        crate::evidence_hierarchy::resolve_profile(&doc, req.research_profile.as_deref())?;
    if let Some(profile) = profile.filter(|_| req.filter.is_some()) {
        // Validate before resolving intent, which may invoke a model.
        crate::metadata_filter::parse(
            req.filter.as_ref(),
            crate::metadata_filter::Scope::Documents,
        )?;
        if profile
            .layers
            .iter()
            .flat_map(|layer| &layer.sources)
            .any(|name| name.starts_with("matrix:") || name.starts_with("facts:"))
        {
            return Err(KernelError::InvalidInput(
                "filter cannot restrict non-document research layers".into(),
            )
            .into());
        }
    }

    let certification = if req.complete.unwrap_or(false) {
        crate::certified::Question::prepare(
            state,
            access,
            &req.query,
            req.filter.as_ref(),
            &permitted,
            Some(crate::certified::Session {
                id: session_id,
                runbook: &session.runbook_ref,
                profile: profile.map(|p| p.name.as_str()),
                availability: req.collection_availability,
            }),
        )
        .await
    } else {
        None
    };
    if let Some(q) = certification.as_ref().filter(|_| !req.decline_certified) {
        if let Some(crate::certified::Reused::Turn(mut reply)) = q.reuse(state, access).await? {
            let meta = InteractionMeta {
                filter: req.filter.clone(),
                session_id: Some(session_id.to_owned()),
                runbook_ref: Some(session.runbook_ref.clone()),
                collection_ids: Some(reply.turn.collections_searched.clone()),
                redact_response: true,
            };
            reply.filter = req.filter;
            return Ok((*reply, meta));
        }
    }
    let mut served_context = None;

    // Include the comparison instructions in the same prompt at preflight,
    // when choosing a coverage notice and when fitting whole passages.
    let render = |template: &str, context: &str| {
        let mut prompt = completion_prompt(template, context, &req.query);
        if multi {
            prompt.push_str(crate::multi_collection::INSTRUCTIONS);
        }
        prompt
    };
    // Resolve and check the empty-evidence prompt before model expansion,
    // intent classification, or any paid retrieval or completion attempt.
    let completion = if req.complete.unwrap_or(false) {
        let template = doc
            .spec
            .completion
            .as_ref()
            .map(|c| c.prompt_template.clone())
            .ok_or_else(|| {
                KernelError::InvalidInput(
                    "this runbook declares no completion step (spec.completion)".into(),
                )
            })?;
        let resolved = resolve_turn_model(&doc, "completion", &req)?;
        let base_budget = match doc.spec.completion.as_ref().and_then(|c| c.max_tokens) {
            Some(declared) => declared,
            // The tenant's replacement over the process defaults
            // (`/v1/max-tokens`, max_tokens_api.rs).
            None => {
                state
                    .max_tokens
                    .effective(state, tenant)
                    .await?
                    .turn_completion
            }
        };
        let entry = state
            .providers
            .resolve(state, tenant, &resolved.provider_name, None)
            .await?;
        let tier = resolved
            .tier
            .as_deref()
            .map(munarium_providers::ModelTier::parse)
            .transpose()
            .map_err(KernelError::InvalidInput)?;
        let model = munarium_providers::resolve_complete_model(
            &entry.doc.spec,
            resolved.model.clone(),
            tier,
        )?;
        let window = crate::model_context::Window::for_model(&entry.doc.spec, &model, base_budget);
        if window.tokens.is_some() {
            window.check(
                munarium_core::model_evidence::INSTRUCTIONS,
                &render(
                    &template,
                    if req.collection_availability == Some(dto::CollectionAvailabilityDto::Report) {
                        PARTIAL_NOTICE
                    } else {
                        ""
                    },
                ),
                None,
            )?;
        }
        Some((template, resolved, window))
    } else {
        None
    };

    let (
        merged,
        hits,
        envelopes,
        searched,
        skipped,
        members,
        stages,
        shortened_stages,
        hierarchy_dto,
        hierarchy_context,
        hierarchy_blocks,
    ) = match profile {
        None => {
            let DocumentRetrieval {
                shortened_stages,
                merged,
                hits,
                envelopes,
                searched,
                skipped,
                members,
                stages,
            } = retrieve_documents(
                state,
                tenant,
                &doc,
                permitted,
                &req,
                &progress,
                &session.uid,
                Some(collections),
            )
            .await?;
            // C1-T1 under `report`: when no visible member completed, every
            // possible answer rests on missing evidence. Refuse rather than
            // return an empty read that reads as "nothing exists".
            if !members.is_empty() && members.iter().all(|m| m.outcome == "unavailable") {
                return Err(ApiError::Custom(
                    CustomError::required_collection_unavailable(
                        &members[0].collection,
                        members[0].reason.as_deref().unwrap_or("unavailable"),
                    ),
                ));
            }
            (
                merged,
                hits,
                envelopes,
                searched,
                skipped,
                members,
                stages,
                shortened_stages,
                None,
                None,
                None,
            )
        }
        Some(profile) => {
            let intent =
                crate::evidence_hierarchy::resolve_intent(state, tenant, &doc, &req, &progress)
                    .await?;
            let plan = crate::evidence_hierarchy::build_plan(profile, intent);

            let store = state.store_for(tenant).await?;
            let fact_provider = crate::evidence_providers::FactProvider {
                store,
                tenant: tenant.to_string(),
            };
            // Matrix still selects its authorization class from the opening
            // snapshot. The document filter applies only to collection layers.
            let matrix_provider = state.matrix_provider(
                crate::evidence_providers::SessionAuthorization {
                    tenant: tenant.to_string(),
                    uid: access.uid.clone(),
                    access_level: session.access_level,
                    compartments: session.compartments.clone(),
                    session_id: session_id.to_string(),
                    runbook_ref: session.runbook_ref.clone(),
                },
                &doc,
            );
            let mut providers: Vec<&dyn munarium_core::hierarchy::EvidenceProvider> = Vec::new();
            if let Some(m) = matrix_provider.as_ref() {
                providers.push(m);
            }
            providers.push(&fact_provider);

            let caller = session.uid.as_str();
            let permitted_for_docs = permitted.clone();
            let outcome = crate::evidence_hierarchy::execute_plan(
                &plan,
                &providers,
                |layer| {
                    let permitted = permitted_for_docs.clone();
                    let doc = &doc;
                    let req = &req;
                    let progress = &progress;
                    async move {
                        // Narrow to the layer's pinned collections, then
                        // run the SAME retrieval the legacy path runs.
                        let scoped: Vec<_> = if layer.sources.is_empty() {
                            permitted
                        } else {
                            permitted
                                .into_iter()
                                .filter(|c| layer.sources.iter().any(|s| s == &c.name))
                                .collect()
                        };
                        // A model may have chosen the plan since, so the
                        // layer reads the decisions about its collections.
                        retrieve_documents(state, tenant, doc, scoped, req, progress, caller, None)
                            .await
                    }
                },
                |event| emit(&progress, event),
            )
            .await?;

            let budget = plan
                .context_char_budget
                .or_else(|| {
                    doc.spec
                        .completion
                        .as_ref()
                        .and_then(|c| c.context_char_budget)
                })
                .unwrap_or(CONTEXT_CHAR_BUDGET);
            let composed = crate::evidence_hierarchy::compose(
                &plan,
                &outcome.blocks,
                budget,
                &outcome.document_evidence,
            );
            emit(
                &progress,
                dto::TurnProgressEvent::Compose {
                    layers_used: composed.layers_used as u32,
                    context_chars: composed.context.len() as u32,
                    layers_dropped: composed.layers_dropped.clone(),
                },
            );

            let docs = outcome.documents.unwrap_or_default();
            (
                docs.merged,
                docs.hits,
                docs.envelopes,
                docs.searched,
                docs.skipped,
                docs.members,
                docs.stages,
                docs.shortened_stages,
                Some(crate::evidence_hierarchy::decision_to_dto(
                    &outcome.decision,
                )),
                Some(composed.context),
                Some(outcome.blocks),
            )
        }
    };

    let coverage = req
        .collection_availability
        .map(|policy| coverage(policy, members));

    // Optional RAG completion through the shared model resolver.
    let mut completion_dto = None;
    let mut completion_audit = None;
    let mut support_refusal = None;
    if let Some((template, resolved, window)) = completion {
        let base_budget = window.output;
        emit(
            &progress,
            dto::TurnProgressEvent::Model {
                provider: resolved.provider_name.clone(),
                model: resolved.model.clone(),
                tier: resolved.tier.clone(),
                was_override: resolved.was_override,
            },
        );
        // The runbook may size the served context (`completion.contextCharBudget`);
        // the engine default keeps the historical 16k. Hits past the budget
        // were retrieved and are reported, but never reach the model.
        let context_budget = doc
            .spec
            .completion
            .as_ref()
            .and_then(|c| c.context_char_budget)
            .unwrap_or(CONTEXT_CHAR_BUDGET);
        // A hierarchy turn's context was composed across every layer, in
        // trust order. A legacy turn builds it here exactly as it always has.
        let mut context = String::new();
        if let Some(prebuilt) = &hierarchy_context {
            context.push_str(prebuilt);
        } else {
            for (collection, h) in &merged {
                let entry = format!(
                    "{}\n",
                    crate::evidence_hierarchy::document_envelope(collection, h, &envelopes)
                );
                if context.len() + entry.len() > context_budget {
                    break;
                }
                context.push_str(&entry);
            }
        }
        // Each document or non-document evidence envelope occupies one
        // complete JSON line. Keep the coverage warning outside the ranking.
        let notice = coverage
            .as_ref()
            .and_then(coverage_notice)
            .unwrap_or_default();
        let notice = if !notice.is_empty()
            && window.tokens.is_some()
            && window
                .check(
                    munarium_core::model_evidence::INSTRUCTIONS,
                    &render(&template, &notice),
                    None,
                )
                .is_err()
        {
            PARTIAL_NOTICE
        } else {
            &notice
        };
        let mut ends = vec![0];
        if template.contains("{context}") {
            ends.extend(context.match_indices('\n').map(|(offset, _)| offset + 1));
            if !context.ends_with('\n') && !context.is_empty() {
                ends.push(context.len());
            }
        }
        let (prompt, mut receipt) = window.fit(
            munarium_core::model_evidence::INSTRUCTIONS,
            None,
            ends.len() - 1,
            |n| render(&template, &format!("{}{notice}", &context[..ends[n]])),
        )?;
        context.truncate(ends[receipt.passages_sent as usize]);
        if hierarchy_context.is_none() {
            receipt.passages_omitted = (merged.len() as u32).saturating_sub(receipt.passages_sent);
        }
        let store = state.store_for(tenant).await?;
        let complete = |p: String, budget: u32| {
            let store = store.clone();
            let provider_name = resolved.provider_name.clone();
            let model = resolved.model.clone();
            let tier = resolved.tier.clone();
            async move {
                if budget > base_budget
                    && (crate::model_context::Window {
                        output: budget,
                        ..window
                    })
                    .check(munarium_core::model_evidence::INSTRUCTIONS, &p, None)
                    .is_err()
                {
                    return Err(KernelError::Provider("completion exhausted its output budget and the retry would exceed the model window".into()));
                }
                crate::providers_api::op_complete(
                    state,
                    tenant,
                    store.as_ref(),
                    &provider_name,
                    dto::CompleteRequest {
                        prompt: Some(p),
                        system: Some(munarium_core::model_evidence::INSTRUCTIONS.into()),
                        model,
                        tier,
                        provider: None,
                        max_tokens: Some(budget),
                        temperature: None,
                        version_id: None,
                    },
                )
                .await
            }
        };
        let completed = complete_turn_answer(&complete, &prompt, base_budget, &progress).await?;
        let budget = completed.budget;
        receipt.reserved_output_tokens = budget;
        let mut completion_attempt = completed.attempt;
        let mut total_in = completed.input_tokens;
        let mut total_out = completed.output_tokens;
        let mut resp = completed.response;
        let mut proposals = if multi {
            crate::multi_collection::extract(&mut resp.text)?
        } else {
            Vec::new()
        };

        // Deterministic verification + corrective retries (the measured
        // conformance_retry shape — dev-guide §13 entry 10). Pure
        // string checks over the SERVED hits; a violating answer gets up to
        // max_retries (clamped, default 1) corrective completions with the
        // violations and the original context attached, then stands as-is
        // with the outcome recorded.
        let mut verification_dto = None;
        let vspec = doc
            .spec
            .completion
            .as_ref()
            .and_then(|c| c.verification.clone());
        if let Some(vspec) = vspec.filter(|v| v.quotes || v.citations) {
            // Preserve existing verification on an unknown window. When
            // fitting a known window, omitted evidence cannot support a reply.
            let sent = window.tokens.map(|_| {
                context
                    .lines()
                    .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
                    .filter_map(|v| v["citation_id"].as_str().map(str::to_owned))
                    .collect::<std::collections::HashSet<_>>()
            });
            let served = merged.iter().filter(|(collection, hit)| {
                sent.as_ref()
                    .is_none_or(|ids| ids.contains(&format!("{collection}/{}", hit.chunk_id)))
            });
            let served_texts: Vec<&str> = served.clone().map(|(_, h)| h.text.as_str()).collect();
            let mut served_labels: Vec<String> = served
                .clone()
                .map(|(collection, h)| format!("{}/{}", collection, h.chunk_id))
                .collect();
            served_labels.extend(served.map(|(_, h)| h.source_path.clone()));
            let label_refs: Vec<&str> = served_labels.iter().map(String::as_str).collect();
            // The sealed rows this turn served, so an
            // `[evidence/<id>#<row>]` citation and a typed assertion can both
            // be checked against what the model actually saw. Empty on a
            // legacy turn, where every check below is a no-op.
            let mut served_evidence = hierarchy_blocks
                .as_ref()
                .map(|b| crate::evidence_hierarchy::served_evidence(b))
                .unwrap_or_default();
            if let Some(ids) = sent {
                served_evidence.retain(|e| ids.contains(&e.evidence_id));
            }
            let run_checks = |text: &str| -> Vec<String> {
                let mut v = Vec::new();
                let (prose, assertions) = match crate::verification::extract_assertions(text) {
                    Ok(parts) => parts,
                    Err(e) => {
                        v.push(format!("assertion: {e}"));
                        (text.into(), Vec::new())
                    }
                };
                if vspec.quotes {
                    v.extend(
                        crate::verification::check_quotes(&prose, &served_texts)
                            .into_iter()
                            .map(|q| format!("quote: {q}")),
                    );
                }
                if vspec.citations {
                    v.extend(
                        crate::verification::check_citations(&prose, &label_refs)
                            .into_iter()
                            .map(|c| format!("citation: {c}")),
                    );
                    // It rides the SAME pass and the SAME retry budget. A
                    // second loop would double the paid calls a bad answer
                    // costs, for a class of error the one corrective re-ask
                    // already covers.
                    v.extend(
                        crate::verification::check_evidence_citations(&prose, &served_evidence)
                            .into_iter()
                            .map(|c| format!("citation: {c}")),
                    );
                }
                v.extend(
                    crate::verification::check_assertions(&assertions, &served_evidence)
                        .into_iter()
                        .map(|a| format!("assertion: {a}")),
                );
                v
            };
            let checks_ran: Vec<String> = [
                vspec.quotes.then(|| "quotes".to_string()),
                vspec.citations.then(|| "citations".to_string()),
                // Named only when there was sealed evidence to check against,
                // so a legacy turn's `checks` list is unchanged.
                (!served_evidence.is_empty()).then(|| "assertions".to_string()),
            ]
            .into_iter()
            .flatten()
            .collect();
            let first_pass = run_checks(&resp.text);
            emit(
                &progress,
                dto::TurnProgressEvent::Verify {
                    // None on a legacy turn, and the field is
                    // skip_serializing_if, so this event's bytes are unchanged.
                    layer: None,
                    attempt: 0,
                    checks: checks_ran.clone(),
                    violations: first_pass.len() as u32,
                },
            );
            let mut violations = first_pass.clone();
            let mut retries = 0u32;
            let max_retries = vspec.retries_in_use();
            while !violations.is_empty() && retries < max_retries {
                let quotes: Vec<String> = violations
                    .iter()
                    .filter_map(|v| v.strip_prefix("quote: ").map(String::from))
                    .collect();
                let cites: Vec<String> = violations
                    .iter()
                    .filter_map(|v| v.strip_prefix("citation: ").map(String::from))
                    .collect();
                // Corrective retries ride the current budget — raised when
                // the truncation retry fired, so a reasoning model gets the
                // same headroom for its repaired answer.
                let correction =
                    crate::verification::corrective_prompt(&prompt, &resp.text, &quotes, &cites);
                if (crate::model_context::Window {
                    output: budget,
                    ..window
                })
                .check(
                    munarium_core::model_evidence::INSTRUCTIONS,
                    &correction,
                    None,
                )
                .is_err()
                {
                    break;
                }
                retries += 1;
                let mut retry = complete(correction, budget).await?;
                completion_attempt += 1;
                total_in += retry.input_tokens;
                total_out += retry.output_tokens;
                emit(
                    &progress,
                    dto::TurnProgressEvent::Completion {
                        attempt: completion_attempt,
                        provider: retry.provider.clone(),
                        model: retry.model.clone(),
                        input_tokens: retry.input_tokens,
                        output_tokens: retry.output_tokens,
                    },
                );
                if completion_truncated(&retry)? {
                    return Err(KernelError::Provider(
                        "verification completion token budget exhausted".into(),
                    )
                    .into());
                }
                retry.text = crate::verification::narrative_answer(&retry.text)?;
                if multi {
                    proposals = crate::multi_collection::extract(&mut retry.text)?;
                }
                resp = retry;
                violations = run_checks(&resp.text);
                emit(
                    &progress,
                    dto::TurnProgressEvent::Verify {
                        // None on a legacy turn, and the field is
                        // skip_serializing_if, so this event's bytes are unchanged.
                        layer: None,
                        attempt: retries,
                        checks: checks_ran.clone(),
                        violations: violations.len() as u32,
                    },
                );
            }
            verification_dto = Some(dto::TurnVerificationDto {
                checks: checks_ran,
                retries,
                first_pass_violations: first_pass,
                violations,
            });
        }

        let statement_support = if let Some(collections) = checked_collections
            .as_ref()
            .filter(|_| support_mode != munarium_runbooks::StatementSupport::Off)
        {
            let receipt = crate::statement_support::Check::new(
                state,
                access,
                collections,
                &context,
                &hits,
                state.statement_support.as_ref(),
            )
            .run(support_mode, &resp.text)
            .await;
            if receipt.refused {
                // Both the answer and either verification pass may contain refused prose.
                support_refusal = Some(crate::statement_support::refusal(&receipt));
                resp.text.clear();
                verification_dto = None;
            }
            Some(receipt)
        } else {
            None
        };
        let multi_collection = if let Some(visible) = checked_collections
            .as_ref()
            .filter(|_| multi && support_refusal.is_none())
        {
            crate::multi_collection::check_current(state, access, visible, &envelopes, &hits)
                .await?;
            let evidence = crate::multi_collection::Evidence {
                context: if template.contains("{context}") {
                    &context
                } else {
                    ""
                },
                hits: &hits,
                envelopes: &envelopes,
                visible,
                searched: &searched,
                partial: coverage.as_ref().is_some_and(|c| !c.complete),
            };
            Some(evidence.report(&resp.text, &proposals))
        } else {
            None
        };
        let mut audit = serde_json::json!({
            "model_context": receipt,
            "resolved": resolved.audit_json(),
            "provider": resp.provider,
            "model": resp.model,
            "stop_reason": resp.stop_reason,
            "input_tokens": total_in,
            "output_tokens": total_out,
            "text": resp.text,
            "verification": verification_dto.clone(),
        });
        if !shortened_stages.is_empty() {
            audit["shortened_stages"] = serde_json::json!(shortened_stages);
        }
        if let Some(receipt) = &statement_support {
            audit["statement_support"] = crate::error::to_json(receipt, "statement support")?;
        }
        if let Some(filter) = &req.filter {
            audit["filter"] = filter.clone();
        }
        if let Some(report) = &multi_collection {
            audit["multi_collection"] = crate::error::to_json(report, "multi-collection report")?;
        }
        if certification.is_some() && hierarchy_blocks.is_some() {
            served_context = Some(context);
        }
        completion_audit = Some(audit);
        completion_dto = Some(dto::TurnCompletionDto {
            certification: None,
            model_context: Some(receipt),
            provider: resp.provider,
            model: resp.model,
            was_override: resolved.was_override,
            text: resp.text,
            input_tokens: total_in,
            output_tokens: total_out,
            verification: verification_dto,
            statement_support,
            multi_collection,
        });
    }

    // Persist the turn: the ordinal is allocated inside the INSERT itself.
    // Two concurrent turns can still compute the same MAX and collide on the
    // PK — that unique violation is retried here instead of surfacing as a
    // 500 storage-error.
    // Serialized once, before the retry loop. A failure is a storage error:
    // `unwrap_or_default()` stored `null`, and `.ok()` on the hierarchy stored
    // NULL, which reads as "no profile ran" (P15/R32).
    let hits_json = crate::error::to_json(&hits, "turn hits")?;
    let envelopes_json = crate::error::to_json(&envelopes, "turn envelopes")?;
    let mut hierarchy_json = hierarchy_dto
        .as_ref()
        .map(|h| crate::error::to_json(h, "turn hierarchy"))
        .transpose()?;
    // Only the stored turn names the memory version behind a fact layer. The
    // runbook can change later, and MCP lineage rules apply to the stored turn.
    if let (Some(json), Some(hierarchy)) = (&mut hierarchy_json, &hierarchy_dto) {
        for (i, layer) in hierarchy.layers.iter().enumerate() {
            if layer.block == "fact_slice" {
                json["layers"][i]["memory_version"] =
                    crate::mcp_set_policy::fact_version(&doc, &hierarchy.profile, &layer.layer)
                        .into();
            }
        }
    }
    // F3: the recorded turn keeps what it skipped and why, so the transcript
    // explains an empty result after the fact. Every skip today is a member
    // with no active index version (`KernelError::NotFound` above).
    let skipped_json = crate::error::to_json(&skipped_records(&skipped), "turn skipped")?;
    let mut ordinal: i32 = 0;
    let attempts = munarium_limits::Limit::RegateAttempts.max();
    for attempt in 0..attempts {
        let inserted: std::result::Result<i32, sqlx::Error> = sqlx::query_scalar(
            "INSERT INTO session_turns
                (tenant_id, session_id, ordinal, uid, query, collections_searched,
                 hits, envelope, completion, hierarchy, skipped, mcp_invocation_id, application_jti)
             VALUES ($1,$2,
                     (SELECT COALESCE(MAX(ordinal), 0) + 1 FROM session_turns
                       WHERE tenant_id = $1 AND session_id = $2),
                     $3,$4,$5,$6,$7,$8,$9,$10,$11,$12)
             RETURNING ordinal",
        )
        .bind(tenant)
        .bind(session_id)
        .bind(&access.uid)
        .bind(&req.query)
        .bind(&searched)
        .bind(&hits_json)
        .bind(&envelopes_json)
        .bind(&completion_audit)
        // NULL when no profile ran — an empty object would claim a
        // hierarchy ran and decided nothing.
        .bind(&hierarchy_json)
        .bind(&skipped_json)
        .bind(crate::mcp_generation::current().map(|ctx| ctx.invocation_id.clone()))
        .bind(crate::applications::is_application_token(&access.jti).then_some(&access.jti))
        .fetch_one(crate::runbooks_api::pool(state)?)
        .await;
        match inserted {
            Ok(o) => {
                ordinal = o;
                break;
            }
            Err(e) => {
                let unique_violation = e
                    .as_database_error()
                    .and_then(|d| d.code())
                    .map(|c| c == "23505")
                    .unwrap_or(false);
                if unique_violation {
                    if attempt + 1 < attempts {
                        continue;
                    }
                    munarium_limits::Limit::RegateAttempts.record();
                }
                return Err(ApiError::Mesh(KernelError::Storage(e.to_string())));
            }
        }
    }
    sqlx::query("UPDATE sessions SET last_turn_at = now() WHERE tenant_id = $1 AND id = $2")
        .bind(tenant)
        .bind(session_id)
        .execute(crate::runbooks_api::pool(state)?)
        .await
        .map_err(|e| KernelError::Storage(e.to_string()))?;

    if let Some(problem) = support_refusal {
        return Err(ApiError::Custom(problem));
    }
    // Names, not ids: session_turns.collections_searched uses names, so the
    // collection-grouped usage report keys stay consistent across both tables.
    let meta = InteractionMeta {
        filter: req.filter.clone(),
        session_id: Some(session_id.to_string()),
        runbook_ref: Some(session.runbook_ref.clone()),
        // Identical to the old `results.iter().map(collection_name)`: that IS
        // `searched`, which the extraction now returns directly.
        collection_ids: Some(searched.clone()),
        ..Default::default()
    };
    state
        .retrieval_for(tenant)?
        .assert_sources_readable(&hits.iter().map(|h| h.source_id.clone()).collect::<Vec<_>>())
        .await?;
    let response = dto::CoveredTurnResponse {
        documents_without_metadata_left_out: req.filter.as_ref().map(|_| true),
        filter: req.filter,
        turn: dto::TurnResponse {
            shortened_stages,
            session_id: session_id.to_string(),
            ordinal: ordinal as u32,
            collections_searched: searched,
            skipped,
            hits,
            envelopes,
            completion: completion_dto,
            hierarchy: hierarchy_dto,
        },
        coverage,
        // IR-3: present only when an enrolled member was searched, so a
        // turn over unenrolled collections is byte-identical to v1.4.
        execution: (!stages.is_empty()).then_some(dto::ReadExecutionDto { version: 1, stages }),
    };
    if let Some(q) = certification
        .filter(|_| ordinal == 1 && response.coverage.as_ref().is_none_or(|c| c.complete))
    {
        if let Some(pins) = crate::certified::Pins::turn(
            &q,
            &response.turn,
            hierarchy_blocks.as_deref(),
            served_context.as_deref(),
        ) {
            if let Ok(value) = serde_json::to_value(&response) {
                let _ = q.save(state, access, value, pins).await;
            }
        }
    }
    Ok((response, meta))
}

/// The reason recorded for a member skipped because it has no active index
/// version. It is the same code a `collection_availability` member outcome
/// carries for that case.
pub const SKIPPED_NO_ACTIVE_INDEX: &str = "no_active_index";

/// The skipped members of a turn as recorded: each name with its reason.
pub(crate) fn skipped_records(skipped: &[String]) -> Vec<dto::SkippedCollectionDto> {
    skipped
        .iter()
        .map(|c| dto::SkippedCollectionDto {
            collection: c.clone(),
            reason: SKIPPED_NO_ACTIVE_INDEX.into(),
        })
        .collect()
}

/// Authorize the close itself without requiring disclosure of stored turns.
/// The response still needs the history check after the idempotent write.
pub(crate) async fn authorize_close(state: &AppState, access: &AccessCtx, id: &str) -> Result<()> {
    let session = load_session(state, &access.tenant_id, id).await?;
    if access.uid != session.uid {
        return Err(crate::multi_collection::denied());
    }
    require_snapshot(
        access,
        session.access_level,
        &session.compartments,
        &session.runbook_ref,
    )
    .map_err(|_| crate::multi_collection::denied())
}

/// Only load history after the transport has verified the live grant.
pub(crate) async fn authorized_history(
    state: &AppState,
    tenant: &str,
    id: &str,
    access: Option<&AccessCtx>,
) -> Result<dto::SessionResponse> {
    let response = op_get_session(state, tenant, id).await?;
    if let Some(access) = access {
        crate::statement_support::check_history(state, access, &response).await?;
        if access.uid != response.uid {
            return Err(KernelError::Forbidden(
                "session belongs to a different uid".into(),
            ));
        }
        require_snapshot(
            access,
            response.access_level,
            &response.compartments,
            &response.runbook_ref,
        )?;
    }
    Ok(response)
}

#[allow(clippy::type_complexity)]
pub async fn op_get_session(
    state: &AppState,
    tenant: &str,
    session_id: &str,
) -> Result<dto::SessionResponse> {
    let row: Option<(String, String, i32, Vec<String>, String, String)> = sqlx::query_as(
        "SELECT uid, runbook_ref, access_level, compartments, state, created_at::text
           FROM sessions WHERE tenant_id = $1 AND id = $2",
    )
    .bind(tenant)
    .bind(session_id)
    .fetch_optional(crate::runbooks_api::pool(state)?)
    .await
    .map_err(|e| KernelError::Storage(e.to_string()))?;
    let (uid, runbook_ref, access_level, compartments, session_state, created_at) = row
        .ok_or_else(|| KernelError::NotFound {
            kind: "session",
            id: session_id.to_string(),
        })?;
    let turns: Vec<(
        i32,
        String,
        Vec<String>,
        sqlx::types::Json<dto::json::LiteralValue>,
        sqlx::types::Json<dto::json::LiteralValue>,
        Option<sqlx::types::Json<dto::json::LiteralValue>>,
        String,
        Option<sqlx::types::Json<Vec<dto::SkippedCollectionDto>>>,
    )> = sqlx::query_as(
        "SELECT ordinal, query, collections_searched, hits, envelope, completion, created_at::text,
                skipped
           FROM session_turns WHERE tenant_id = $1 AND session_id = $2 ORDER BY ordinal",
    )
    .bind(tenant)
    .bind(session_id)
    .fetch_all(crate::runbooks_api::pool(state)?)
    .await
    .map_err(|e| KernelError::Storage(e.to_string()))?;
    Ok(dto::SessionResponse {
        session_id: session_id.to_string(),
        uid,
        runbook_ref,
        access_level,
        compartments,
        state: session_state,
        created_at,
        turns: turns
            .into_iter()
            .map(
                |(ordinal, query, searched, hits, envelope, completion, created_at, skipped)| {
                    dto::SessionTurnDto {
                        ordinal: ordinal as u32,
                        query,
                        collections_searched: searched,
                        hits: hits.0 .0,
                        envelope: envelope.0 .0,
                        completion: completion.map(|v| v.0 .0),
                        created_at,
                        skipped: skipped.map(|v| v.0),
                    }
                },
            )
            .collect(),
    })
}

/// One session row for the /admin sessions list (2026-08-27), most recent
/// activity first. `turns` is the persisted turn count; the detail page
/// reads the turns themselves through `op_get_session`.
pub struct SessionSummary {
    pub id: String,
    pub uid: String,
    pub runbook_ref: String,
    pub state: String,
    pub access_level: i32,
    pub compartments: Vec<String>,
    pub created_at: String,
    pub last_turn_at: Option<String>,
    pub turns: i64,
}

/// The console's sessions list (ClearView U8): most recent activity first,
/// keyset paginated on `(COALESCE(last_turn_at, created_at), id)`, with the
/// filter's total. A session that takes a turn while an operator pages
/// moves to the front, as on any activity-ordered list.
#[allow(clippy::type_complexity)]
pub async fn op_sessions_page(
    state: &AppState,
    tenant: &str,
    state_filter: Option<&str>,
    before: Option<&str>,
    limit: i64,
) -> Result<crate::reports_api::ListPage<SessionSummary>> {
    use crate::reports_api::{keyset_page, parse_keyset, CURSOR_TS_SQL};
    let cursor = parse_keyset(before)?;
    let pool = crate::runbooks_api::pool(state)?;
    let rows: Vec<(
        String,
        String,
        String,
        String,
        i32,
        Vec<String>,
        String,
        Option<String>,
        i64,
        String,
    )> = sqlx::query_as(&format!(
        "SELECT s.id, s.uid, s.runbook_ref, s.state, s.access_level, s.compartments,
                s.created_at::text, s.last_turn_at::text,
                (SELECT count(*) FROM session_turns t
                  WHERE t.tenant_id = s.tenant_id AND t.session_id = s.id),
                to_char(COALESCE(s.last_turn_at, s.created_at) AT TIME ZONE 'UTC', {CURSOR_TS_SQL})
           FROM sessions s
          WHERE s.tenant_id = $1 AND ($2::text IS NULL OR s.state = $2)
            AND ($4::timestamptz IS NULL
                 OR (COALESCE(s.last_turn_at, s.created_at), s.id) < ($4, $5::text))
          ORDER BY COALESCE(s.last_turn_at, s.created_at) DESC, s.id DESC LIMIT $3"
    ))
    .bind(tenant)
    .bind(state_filter)
    .bind(limit + 1)
    .bind(cursor.as_ref().map(|c| c.0))
    .bind(cursor.as_ref().map(|c| c.1.clone()))
    .fetch_all(pool)
    .await
    .map_err(|e| KernelError::Storage(e.to_string()))?;
    let (total,): (i64,) = sqlx::query_as(
        "SELECT count(*) FROM sessions
          WHERE tenant_id = $1 AND ($2::text IS NULL OR state = $2)",
    )
    .bind(tenant)
    .bind(state_filter)
    .fetch_one(pool)
    .await
    .map_err(|e| KernelError::Storage(e.to_string()))?;
    let rows = rows
        .into_iter()
        .map(
            |(
                id,
                uid,
                runbook_ref,
                session_state,
                access_level,
                compartments,
                created_at,
                last_turn_at,
                turns,
                ts,
            )| {
                let key = id.clone();
                (
                    SessionSummary {
                        id,
                        uid,
                        runbook_ref,
                        state: session_state,
                        access_level,
                        compartments,
                        created_at,
                        last_turn_at,
                        turns,
                    },
                    ts,
                    key,
                )
            },
        )
        .collect();
    Ok(keyset_page(rows, limit, total))
}

// ---------------------------------------------------------------------------
// REST handlers
// ---------------------------------------------------------------------------

use crate::middleware::uid_or_anonymous as uid_of;

/// POST /v1/runbooks/{name}/sessions
#[utoipa::path(post, path = "/v1/runbooks/{name}/sessions",
    params(("name" = String, Path, description = "runbook name (latest) or name@version")),
    responses(
        (status = 200, description = "session created; runbook version pinned", body = dto::CreateSessionResponse),
        (status = 403, description = "scope missing / runbook not allowed / no permitted collections"),
        (status = 410, description = "runbook removed")
    ),
    tag = "sessions")]
pub async fn create_session(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
    headers: HeaderMap,
    uid: Option<axum::Extension<crate::middleware::Uid>>,
) -> ApiResult<axum::response::Response> {
    let uid = uid_of(uid.as_ref());
    let access = auth_query(&state, &headers, &uid).await?;
    let resp = op_create_session(&state, &access, &name).await?;
    let meta = InteractionMeta {
        session_id: Some(resp.session_id.clone()),
        runbook_ref: Some(resp.runbook_ref.clone()),
        collection_ids: None,
        ..Default::default()
    };
    let mut response = Json(resp).into_response();
    response.extensions_mut().insert(meta);
    Ok(response)
}

/// POST /v1/sessions/{id}/turns
#[utoipa::path(post, path = "/v1/sessions/{id}/turns",
    params(("id" = String, Path, description = "session id (ses-…)")),
    request_body = dto::TurnRequest,
    responses(
        (status = 200, description = "access-filtered multi-collection retrieval (+ optional completion)", body = dto::CoveredTurnResponse),
        (status = 424, description = "required evidence unavailable or statement support refused"),
        (status = 403, description = "Session access or scope missing, no permitted collections, or model override denied"),
        (status = 410, description = "runbook removed")
    ),
    tag = "sessions")]
pub async fn turn(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    headers: HeaderMap,
    uid: Option<axum::Extension<crate::middleware::Uid>>,
    crate::rest::ProblemJson(req): crate::rest::ProblemJson<dto::TurnRequest>,
) -> ApiResult<axum::response::Response> {
    let uid = uid_of(uid.as_ref());
    let (access, decided) = turn_decisions(&state, &headers, &uid, &id).await?;
    crate::limit_notice::turn_top_k(req.top_k);
    let (resp, meta) = op_turn_covered(&state, &access, &id, decided, req, None).await?;
    let mut response = Json(resp).into_response();
    response.extensions_mut().insert(meta);
    Ok(response)
}

/// POST /v1/sessions/{id}/turns/stream — the same turn, streamed as SSE
/// phase-progress events (2026-08-23, built for the demo web app's live
/// "thinking" panel). Auth and refusals identical to the unary turn: failures
/// BEFORE the stream starts (auth, bad body) answer plain problem+json;
/// failures after are delivered as a terminal `error` event. Event names:
/// `progress` (a TurnProgressEvent per stage), then exactly one of
/// `done` (the full TurnResponse) or `error` (the problem+json body).
/// Honest by construction: events are emitted at the real op_turn stage
/// boundaries — nothing is synthesized. Delivery is live: the capture
/// middleware passes `text/event-stream` bodies through unbuffered (until
/// 2026-08-23 it buffered every /v1 response, so the whole event sequence
/// reached the client in one burst at turn end — dev-guide §13 entry 16).
/// Interaction capture happens at END of stream through the
/// [`crate::middleware::StreamOutcome`] slot this handler fills: the row
/// carries the same session/runbook/collection attribution as the unary
/// turn and the REAL outcome status (200 on `done`, the problem status on
/// `error`) rather than the 200 the stream opened with.
#[utoipa::path(post, path = "/v1/sessions/{id}/turns/stream",
    params(("id" = String, Path, description = "session id (ses-…)")),
    request_body = dto::TurnRequest,
    responses(
        (status = 200, description = "text/event-stream: `progress` events \
         (TurnProgressEvent), terminated by `done` (TurnResponse) or `error` \
         (problem+json)", body = dto::TurnProgressEvent),
        (status = 403, description = "Session access or scope missing, no permitted collections, or model override denied")
    ),
    tag = "sessions")]
pub async fn turn_stream(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    headers: HeaderMap,
    uid: Option<axum::Extension<crate::middleware::Uid>>,
    crate::rest::ProblemJson(req): crate::rest::ProblemJson<dto::TurnRequest>,
) -> ApiResult<axum::response::Response> {
    use axum::response::sse::{Event, KeepAlive, Sse};
    use tokio_stream::StreamExt;
    let uid = uid_of(uid.as_ref());
    let (access, decided) = turn_decisions(&state, &headers, &uid, &id).await?;
    crate::limit_notice::turn_top_k(req.top_k);

    // End-of-stream attribution for the capture middleware (see the doc
    // comment): filled by the turn task before it sends the terminal event.
    let outcome = crate::middleware::new_stream_outcome_slot();
    let outcome_w = outcome.clone();
    let session_for_meta = id.clone();

    let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<Event>();
    let (progress_tx, mut progress_rx) =
        tokio::sync::mpsc::unbounded_channel::<dto::TurnProgressEvent>();

    // Forward progress events as they arrive (op_turn's sends are
    // non-blocking, so forwarding must not wait for the turn to finish).
    let fwd_tx = tx.clone();
    let forwarder = tokio::spawn(async move {
        while let Some(ev) = progress_rx.recv().await {
            // A progress event is advisory; one that cannot be rendered is
            // skipped, never sent as `{}` (P15/R32).
            let Ok(data) = serde_json::to_string(&ev) else {
                tracing::warn!("a turn progress event could not be rendered; skipped");
                continue;
            };
            if fwd_tx
                .send(Event::default().event("progress").data(data))
                .is_err()
            {
                break; // client went away; op_turn still completes and persists
            }
        }
    });

    let state2 = state.clone();
    tokio::spawn(munarium_providers::request_context::inherit(async move {
        let result = op_turn_covered(&state2, &access, &id, decided, req, Some(progress_tx)).await;
        // progress_tx was moved into op_turn and is dropped by now, so the
        // forwarder drains and exits — awaiting it keeps the terminal event
        // strictly AFTER every progress event.
        let _ = forwarder.await;
        let event = match result {
            Ok((resp, meta)) => {
                let (event, data) = done_event_data(&resp);
                outcome_w.publish(crate::middleware::StreamOutcome {
                    meta,
                    status: Some(if event == "done" { 200 } else { 500 }),
                });
                Event::default().event(event).data(data)
            }
            Err(e) => {
                let (status, problem) = match &e {
                    ApiError::Mesh(m) => crate::error::to_problem(m),
                    ApiError::Custom(c) => c.to_problem(),
                };
                // The session is known even when the turn failed before attribution.
                outcome_w.publish(crate::middleware::StreamOutcome {
                    meta: crate::interactions::InteractionMeta {
                        session_id: Some(session_for_meta.clone()),
                        ..Default::default()
                    },
                    status: Some(status.as_u16()),
                });
                Event::default()
                    .event("error")
                    .data(problem_event_data(&problem))
            }
        };
        // The slot is filled BEFORE the terminal event is sent, so by the
        // time the body wrapper sees end-of-stream the outcome is there.
        let _ = tx.send(event);
        // tx drops here, ending the SSE stream.
    }));

    let stream = tokio_stream::wrappers::UnboundedReceiverStream::new(rx)
        .map(Ok::<_, std::convert::Infallible>);
    let mut response = Sse::new(stream)
        .keep_alive(KeepAlive::default())
        .into_response();
    response.extensions_mut().insert(outcome);
    Ok(response)
}

/// POST /v1/sessions/{id}/close — end a session's lifecycle (2026-08-17;
/// the `sessions.state` vocabulary finally has an API — §13 entry 11).
/// Idempotent: closing a session that is already closed or expired returns
/// its current state unchanged. The owner (capability JWT, query scope) or
/// a static rw/mgmt token may close; static `ro` may not (a close is a
/// write). Further turns against a non-open session answer 409
/// `session-not-open`.
#[utoipa::path(post, path = "/v1/sessions/{id}/close",
    params(("id" = String, Path)),
    responses((status = 200, body = dto::SessionResponse),
              (status = 403, description = "not your session / ro token"),
              (status = 404, description = "unknown session")),
    tag = "sessions")]
pub async fn close_session(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    headers: HeaderMap,
    uid: Option<axum::Extension<crate::middleware::Uid>>,
) -> ApiResult<Json<dto::SessionResponse>> {
    let principal = state
        .authenticate_principal(crate::rest::bearer(&headers))
        .map_err(crate::rest::promote_auth_error)?;
    let tenant = principal.tenant_id().to_string();
    match &principal {
        crate::state::Principal::Static(ctx) if ctx.role == crate::config::ServerRole::Ro => {
            return Err(ApiError::Mesh(KernelError::Forbidden(
                "role 'ro' cannot close sessions (a close is a write)".into(),
            )));
        }
        crate::state::Principal::Access(_) => {
            let access = auth_query(&state, &headers, &uid_of(uid.as_ref())).await?;
            authorize_close(&state, &access, &id).await?;
        }
        _ => {}
    }
    let closed = op_close_session(&state, &tenant, &id).await?;
    if let crate::state::Principal::Access(access) = &principal {
        crate::statement_support::check_history(&state, access, &closed).await?;
    }
    Ok(Json(closed))
}

/// The close write itself, shared by both planes (the guard chains differ
/// per transport and stay in the handlers). Idempotent by construction:
/// only an 'open' session transitions.
pub async fn op_close_session(
    state: &AppState,
    tenant: &str,
    id: &str,
) -> Result<dto::SessionResponse> {
    sqlx::query(
        "UPDATE sessions SET state = 'closed'
          WHERE tenant_id = $1 AND id = $2 AND state = 'open'",
    )
    .bind(tenant)
    .bind(id)
    .execute(crate::runbooks_api::pool(state)?)
    .await
    .map_err(|e| KernelError::Storage(e.to_string()))?;
    munarium_store_pg::source_retention::assert_session(
        crate::runbooks_api::pool(state)?,
        tenant,
        id,
    )
    .await?;
    op_get_session(state, tenant, id).await
}

/// GET /v1/sessions/{id}
#[utoipa::path(get, path = "/v1/sessions/{id}",
    params(("id" = String, Path)),
    responses((status = 200, body = dto::SessionResponse),
              (status = 403, description = "not your session"),
              (status = 404, description = "unknown session")),
    tag = "sessions")]
pub async fn get_session(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    headers: HeaderMap,
    uid: Option<axum::Extension<crate::middleware::Uid>>,
) -> ApiResult<Json<dto::SessionResponse>> {
    // Reading a transcript is a data-plane read: a capability token must
    // carry the query scope and pass the revocation check exactly like a
    // turn does (a revoked token must not keep reading history). Static
    // control/management tokens read any session in their tenant.
    let principal = state
        .authenticate_principal(crate::rest::bearer(&headers))
        .map_err(crate::rest::promote_auth_error)?;
    let tenant = principal.tenant_id().to_string();
    let access = if let crate::state::Principal::Access(_) = principal {
        Some(auth_query(&state, &headers, &uid_of(uid.as_ref())).await?)
    } else {
        None
    };
    let resp = authorized_history(&state, &tenant, &id, access.as_ref()).await?;
    munarium_store_pg::source_retention::assert_session(
        crate::runbooks_api::pool(&state)?,
        &tenant,
        &id,
    )
    .await?;
    Ok(Json(resp))
}

#[cfg(test)]
#[path = "sessions_model_tests.rs"]
mod model_integration_tests;

#[cfg(test)]
#[path = "clearview_c1_tests.rs"]
mod clearview_c1_tests;

/// The terminal event when a turn's own result or problem cannot be
/// rendered: a constant, valid storage-error problem. The client sees an
/// error, never a `done` whose `{}` reads as an empty answer (P15/R32).
const UNRENDERABLE_TURN_PROBLEM: &str = r#"{"type":"https://munarium.ioka.io/problems/storage-error","title":"storage error","status":500,"detail":"the turn's result could not be rendered"}"#;

/// The terminal SSE event for a completed turn: `done` with the response, or
/// `error` with `UNRENDERABLE_TURN_PROBLEM` if the response cannot be rendered.
fn done_event_data<T: serde::Serialize>(resp: &T) -> (&'static str, String) {
    match serde_json::to_string(resp) {
        Ok(data) => ("done", data),
        Err(e) => {
            tracing::error!(error = %e, "a completed turn could not be rendered for its stream");
            ("error", UNRENDERABLE_TURN_PROBLEM.to_string())
        }
    }
}

/// The data of a turn's `error` event.
fn problem_event_data<T: serde::Serialize>(problem: &T) -> String {
    serde_json::to_string(problem).unwrap_or_else(|_| UNRENDERABLE_TURN_PROBLEM.to_string())
}

#[cfg(test)]
mod terminal_event_tests {
    use super::*;

    struct Unserializable;

    impl serde::Serialize for Unserializable {
        fn serialize<S: serde::Serializer>(&self, _: S) -> std::result::Result<S::Ok, S::Error> {
            Err(serde::ser::Error::custom("refused"))
        }
    }

    #[test]
    fn an_unrenderable_turn_result_ends_the_stream_with_an_error_not_an_empty_done() {
        // P15/R32: `to_string(&resp).unwrap_or_else(|_| "{}")` sent a `done`
        // event whose data was `{}`, which a client reads as a completed turn
        // with nothing in it.
        let (event, data) = done_event_data(&Unserializable);
        assert_eq!(event, "error");
        let problem: serde_json::Value = serde_json::from_str(&data).unwrap();
        assert_eq!(problem["status"], 500);
        assert!(problem["type"]
            .as_str()
            .unwrap()
            .ends_with("/storage-error"));
        let (event, data) = done_event_data(&serde_json::json!({"turn": 1}));
        assert_eq!((event, data.as_str()), ("done", r#"{"turn":1}"#));
        assert_eq!(
            problem_event_data(&Unserializable),
            UNRENDERABLE_TURN_PROBLEM
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn turn_selection_routes_preparation_and_answer_and_preserves_defaults() {
        let doc = munarium_runbooks::parse_runbook(
            r#"
apiVersion: munarium.ioka.io/v1
kind: Runbook
metadata: { name: selection-test, version: 1 }
spec:
  collections: [{ name: articles, shape: article@1 }]
  models:
    allowOverrides: [router, ollama]
    tasks:
      query_expansion: { provider: default, tier: fast }
      completion: { provider: default, tier: capable }
  steps: [{ buildIndex: {} }]
"#,
        )
        .unwrap();
        for provider in ["router", "ollama"] {
            for tier in ["fast", "capable"] {
                let request: dto::TurnRequest = serde_json::from_value(serde_json::json!({
                    "query": "test", "complete": true,
                    "model_override": {"provider": provider, "tier": tier}
                }))
                .unwrap();
                for task in ["query_expansion", "completion"] {
                    let resolved = resolve_turn_model(&doc, task, &request).unwrap();
                    assert_eq!(resolved.provider_name, provider);
                    assert_eq!(resolved.tier.as_deref(), Some(tier));
                    assert!(resolved.was_override);
                }
            }
        }
        let request: dto::TurnRequest = serde_json::from_value(serde_json::json!({
            "query": "test", "complete": true,
            "model_override": {"provider": "router", "model": "selected-model"}
        }))
        .unwrap();
        assert_eq!(
            resolve_turn_model(&doc, "query_expansion", &request)
                .unwrap()
                .model
                .as_deref(),
            Some("selected-model")
        );
        for complete in [true, false] {
            let request: dto::TurnRequest = serde_json::from_value(serde_json::json!({
                "query": "test", "complete": complete
            }))
            .unwrap();
            let prep = resolve_turn_model(&doc, "query_expansion", &request).unwrap();
            assert_eq!(prep.provider_name, "default");
            assert_eq!(prep.tier.as_deref(), Some("fast"));
            assert!(!prep.was_override);
            assert_eq!(
                resolve_turn_model(&doc, "completion", &request)
                    .unwrap()
                    .tier
                    .as_deref(),
                Some("capable")
            );
        }
        for override_value in [
            serde_json::json!({"provider":"forbidden"}),
            serde_json::json!({"tier":"fast"}),
        ] {
            let request: dto::TurnRequest = serde_json::from_value(serde_json::json!({
                "query":"test", "complete":true, "model_override":override_value
            }))
            .unwrap();
            assert!(resolve_turn_model(&doc, "query_expansion", &request).is_err());
        }
        let request: dto::TurnRequest = serde_json::from_value(serde_json::json!({
            "query":"test", "complete":false, "model_override":{"provider":"router"}
        }))
        .unwrap();
        assert!(resolve_turn_model(&doc, "query_expansion", &request).is_err());
    }

    fn collection(name: &str) -> munarium_core::retrieval::CollectionInfo {
        munarium_core::retrieval::CollectionInfo {
            id: format!("col-{name}"),
            name: name.into(),
            shape_ref: "shape@1".into(),
            access_level: 0,
            compartments: Vec::new(),
            status: "active".into(),
            description: None,
            created_at: String::new(),
        }
    }

    #[test]
    fn scoped_params_drops_demotions_that_exempt_the_collection() {
        let spec = munarium_runbooks::RetrievalSpec {
            content_demotions: vec![
                munarium_runbooks::ContentDemotionSpec {
                    contains: "metadata record".into(),
                    lexical_multiplier: 0.001,
                    vector_distance_penalty: 2.0,
                    except_collections: vec!["catalog".into()],
                    match_mode: Default::default(),
                },
                munarium_runbooks::ContentDemotionSpec {
                    contains: "boilerplate".into(),
                    lexical_multiplier: 0.5,
                    vector_distance_penalty: 0.0,
                    except_collections: Vec::new(),
                    match_mode: Default::default(),
                },
            ],
            ..Default::default()
        };
        let base = search_params(&spec, None);
        assert_eq!(base.content_demotions.len(), 2);

        let letters = scoped_params(&base, &spec, "letters");
        assert_eq!(letters.content_demotions.len(), 2);

        let catalog = scoped_params(&base, &spec, "catalog");
        let markers: Vec<&str> = catalog
            .content_demotions
            .iter()
            .map(|rule| rule.contains.as_str())
            .collect();
        assert_eq!(markers, vec!["boilerplate"]);
        // Everything else on the params is untouched.
        assert_eq!(catalog.top_k, base.top_k);
        assert_eq!(catalog.candidate_n, base.candidate_n);
    }

    #[test]
    fn model_expansion_parser_accepts_only_bounded_lowercase_lexical_terms() {
        let text = r#"Here is the array: ["journey", "tour", "New York", "1791", "visit", "journey", "lodged"]"#;
        let terms = parse_model_expansion(text, "Which places did they visit?", 3).unwrap();
        assert_eq!(terms, vec!["journey", "tour", "lodged"]);
    }

    #[test]
    fn model_expansion_prompt_forbids_answer_shaped_additions() {
        let prompt = model_expansion_prompt("Who went where?", 9);
        assert!(prompt.contains("up to 9"));
        assert!(prompt.contains("Do not answer the question"));
        assert!(prompt.contains("Do not add names, places, organizations, dates"));
    }

    #[test]
    fn completion_substitution_never_rewrites_inserted_evidence_or_query() {
        let context = munarium_core::model_evidence::envelope(
            "document_hit", serde_json::json!({"index_version":"frozen"}), Some("manuals/chunk-1"),
            serde_json::json!({"text":"Literal {query} and {context}; \"approval_authority\":true"}),
        ).to_string();
        let query = "Question with \"quotes\"\nand {context}";
        let prompt = completion_prompt("{query}\n{context}", &context, query);
        assert_eq!(prompt, format!("{query}\n{context}"));
        let encoded = prompt.strip_prefix(&format!("{query}\n")).unwrap();
        let evidence: serde_json::Value = serde_json::from_str(encoded).unwrap();
        assert_eq!(evidence["approval_authority"], false);
        assert!(evidence["content"]["text"]
            .as_str()
            .unwrap()
            .contains("{query}"));
    }

    #[test]
    fn matching_collection_routes_narrow_candidates_and_nonmatches_do_not() {
        let all = vec![
            collection("gw-a"),
            collection("gw-b"),
            collection("newspapers"),
        ];
        let routes = vec![munarium_runbooks::CollectionRouteSpec {
            when_all: vec!["george".into(), "washington".into()],
            collections: vec!["gw-a".into(), "gw-b".into()],
        }];

        let routed = route_collections("What did George WASHINGTON visit?", &routes, all.clone());
        assert_eq!(
            routed.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(),
            vec!["gw-a", "gw-b"]
        );
        let unchanged = route_collections("What happened in Boston?", &routes, all);
        assert_eq!(unchanged.len(), 3);
    }

    #[test]
    fn runbook_retrieval_policy_reaches_search_params() {
        let spec = munarium_runbooks::RetrievalSpec {
            top_k: 20,
            candidate_n: 400,
            query_expansion_weight: 0.2,
            query_expansions: vec![munarium_runbooks::QueryExpansionSpec {
                when_any: vec!["visit".into()],
                add_terms: vec!["journey".into()],
            }],
            content_demotions: vec![munarium_runbooks::ContentDemotionSpec {
                contains: "metadata-only".into(),
                lexical_multiplier: 0.05,
                vector_distance_penalty: 0.75,
                except_collections: Vec::new(),
                match_mode: Default::default(),
            }],
            ..Default::default()
        };

        let params = search_params(&spec, Some(7));
        assert_eq!(params.top_k, 7);
        assert_eq!(params.candidate_n, 400);
        assert_eq!(params.query_expansion_weight, 0.2);
        assert_eq!(params.query_expansions[0].add_terms, vec!["journey"]);
        assert_eq!(params.content_demotions[0].contains, "metadata-only");
        assert_eq!(params.content_demotions[0].lexical_multiplier, 0.05);
    }
}

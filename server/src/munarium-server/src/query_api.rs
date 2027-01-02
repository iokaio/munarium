// SPDX-License-Identifier: Apache-2.0
//! Collection-scoped answers: Server owns governance, retrieval and composition.
use crate::{
    answers_api::{AnswerContent, AnswerRequest, AnswerResponse, AnswerSource, SourceReference},
    error::ApiError,
    governance_api::{self, CollectionGovernance, Publication, QueryPolicy},
    state::AppState,
};
use axum::{
    extract::{Path, Query, State},
    http::HeaderMap,
    Json,
};
use chrono::{NaiveDate, Utc};
use munarium_core::{
    retrieval::{CollectionInfo, CollectionSearchResult, SearchParams},
    KernelError,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    sync::Arc,
};
use utoipa::ToSchema;

#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CollectionQuery {
    /// Always take the ordinary path.
    #[serde(default)]
    pub decline_certified: bool,
    /// Optional publication_ids, source_path_prefixes, media_types and an inclusive document_date range. Match any value in each list and all supplied keys.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(value_type=Option<Object>)]
    pub filter: Option<serde_json::Value>,
    pub question: String,
    pub collections: Vec<String>,
    /// Governing business date; defaults to today. It is not a caller version pin.
    pub effective_on: Option<String>,
    /// Attribute each statement and report conflicts that the model proposes
    /// between the named collections. Without it nothing changes.
    #[serde(default)]
    pub multi_collection: bool,
}
#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct CollectionQueryResponse {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub certification: Option<munarium_api_types::CertificationDto>,
    /// Retrieval and expansion stages that used a shorter query.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub shortened_stages: Vec<String>,
    /// The applied restriction. Absent on legacy requests.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(value_type=Option<Object>)]
    pub filter: Option<serde_json::Value>,
    /// Missing values cannot match. This describes the rule without a count.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub documents_without_metadata_left_out: Option<bool>,
    /// Present only if more matching terms existed than could be added.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub vocabulary_truncated: bool,
    #[serde(flatten)]
    pub answer: AnswerResponse,
    pub governance_revisions: BTreeMap<String, i64>,
    pub vocabulary_revisions: BTreeMap<String, i64>,
    pub effective_on: String,
    /// ClearView IR-3: the enrolled members' inference stage receipts, each
    /// naming its collection id. Present only when an enrolled collection
    /// was searched, so a query of unenrolled collections is unchanged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution: Option<munarium_api_types::ReadExecutionDto>,
}

#[derive(Debug, Default, Deserialize, utoipa::IntoParams)]
#[serde(deny_unknown_fields)]
pub struct PublicationDate {
    pub effective_on: Option<String>,
}

/// Authorize a retained original without downloading it or invoking a model.
/// The ingesting application owns the mapping from this identity to its bytes.
#[utoipa::path(get, path="/v1.2/collections/{id}/publications/{publication_id}",
    params(("id"=String,Path),("publication_id"=String,Path),PublicationDate),
    responses((status=200,body=Publication),(status=403,description="historical clearance required"),(status=404,description="publication unavailable")), tag="answers")]
pub async fn authorize_publication(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    uid: Option<axum::Extension<crate::middleware::Uid>>,
    Path((id, publication_id)): Path<(String, String)>,
    Query(query): Query<PublicationDate>,
) -> Result<Json<Publication>, ApiError> {
    let uid = crate::middleware::uid_or_anonymous(uid.as_ref());
    let access =
        crate::rest::data_plane_access(&state, &headers, &uid, munarium_access::SCOPE_QUERY)
            .await?;
    let (publication, snapshot, target) =
        resolve_publication(&state, &access, &id, &publication_id, &query).await?;
    // Re-read both authorization and policy after resolving the original.
    recheck(&state, &headers, &uid, &[snapshot], &[target]).await?;
    state
        .retrieval_for(&access.tenant_id)?
        .assert_sources_readable(std::slice::from_ref(&publication.source_id))
        .await?;
    Ok(Json(publication))
}

/// As [`authorize_publication`] for a caller whose token this request has just
/// looked up. The token is not looked up again.
pub(crate) async fn publication_for(
    state: &Arc<AppState>,
    access: &munarium_access::AccessCtx,
    id: &str,
    publication_id: &str,
    query: &PublicationDate,
) -> Result<Publication, ApiError> {
    let (publication, snapshot, target) =
        resolve_publication(state, access, id, publication_id, query).await?;
    recheck_as(state, access, &[snapshot], &[target]).await?;
    state
        .retrieval_for(&access.tenant_id)?
        .assert_sources_readable(std::slice::from_ref(&publication.source_id))
        .await?;
    Ok(publication)
}

async fn resolve_publication(
    state: &Arc<AppState>,
    access: &munarium_access::AccessCtx,
    id: &str,
    publication_id: &str,
    query: &PublicationDate,
) -> Result<(Publication, Snapshot, Target), ApiError> {
    let hidden = || KernelError::NotFound {
        kind: "publication",
        id: publication_id.to_owned(),
    };
    let info = governance_api::collection(state, &access.tenant_id, id).await?;
    if info.status != "active" || !access.permits(info.access_level, &info.compartments) {
        return Err(hidden().into());
    }
    let policy = governance_api::load(state, &access.tenant_id, &info.id)
        .await?
        .ok_or_else(hidden)?;
    let today = Utc::now().date_naive();
    let at = query
        .effective_on
        .as_deref()
        .map(|s| NaiveDate::parse_from_str(s, "%Y-%m-%d"))
        .transpose()
        .map_err(|_| KernelError::InvalidInput("invalid effective date".into()))?
        .unwrap_or(today);
    if at > today {
        return Err(KernelError::InvalidInput("future date is unavailable".into()).into());
    }
    if at < today && access.level < policy.query.historical_access_level {
        return Err(KernelError::Forbidden(
            "historical collection access requires additional clearance".into(),
        )
        .into());
    }
    let publication = governance_api::governing(&policy, at)?
        .unwrap_or_default()
        .into_iter()
        .find(|p| p.id == publication_id)
        .cloned()
        .ok_or_else(hidden)?;
    let member =
        governance_api::collection(state, &access.tenant_id, &publication.collection).await?;
    if member.status != "active"
        || member.access_level > info.access_level
        || member.access_level > access.level
    {
        return Err(hidden().into());
    }
    let snapshot = Snapshot {
        vocabulary_revision: crate::vocabulary_api::revision(state, &access.tenant_id, &info.id)
            .await?,
        info: info.clone(),
        policy: Some(policy),
    };
    let target = Target {
        info: member,
        parent: info.id,
        publication: Some(publication.clone()),
        lexical_domain: String::new(),
    };
    Ok((publication, snapshot, target))
}
struct Snapshot {
    info: CollectionInfo,
    policy: Option<CollectionGovernance>,
    vocabulary_revision: i64,
}
#[derive(Clone)]
struct Target {
    info: CollectionInfo,
    parent: String,
    publication: Option<Publication>,
    lexical_domain: String,
}
fn no_answer(status: &str) -> AnswerResponse {
    AnswerResponse {
        model_context: None,
        api_version: "1.2".into(),
        content: AnswerContent {
            status: status.into(),
            answer: if status == "review" {
                "The files require a governing-version review before an answer can be prepared."
            } else {
                "No answer was found in the available files."
            }
            .into(),
            citations: vec![],
        },
        references: vec![],
        provider: String::new(),
        model: String::new(),
        input_tokens: 0,
        output_tokens: 0,
        multi_collection: None,
    }
}
fn unavailable() -> ApiError {
    KernelError::Forbidden("collection scope or governance changed during query".into()).into()
}

async fn recheck(
    state: &Arc<AppState>,
    headers: &HeaderMap,
    uid: &str,
    snapshots: &[Snapshot],
    targets: &[Target],
) -> Result<(), ApiError> {
    let access =
        crate::rest::data_plane_access(state, headers, uid, munarium_access::SCOPE_QUERY).await?;
    recheck_as(state, &access, snapshots, targets).await
}

/// [`recheck`] without the look-up of the token.
async fn recheck_as(
    state: &Arc<AppState>,
    access: &munarium_access::AccessCtx,
    snapshots: &[Snapshot],
    targets: &[Target],
) -> Result<(), ApiError> {
    for snapshot in snapshots {
        let info = governance_api::collection(state, &access.tenant_id, &snapshot.info.id).await?;
        if info.status != "active"
            || !access.permits(info.access_level, &info.compartments)
            || governance_api::load(state, &access.tenant_id, &info.id)
                .await?
                .map_or(0, |p| p.revision)
                != snapshot.policy.as_ref().map_or(0, |p| p.revision)
            || crate::vocabulary_api::revision(state, &access.tenant_id, &info.id).await?
                != snapshot.vocabulary_revision
        {
            return Err(unavailable());
        }
    }
    for target in targets {
        state
            .retrieval_for(&access.tenant_id)?
            .assert_scope_readable("collection", &target.info.id)
            .await?;
        let info = governance_api::collection(state, &access.tenant_id, &target.info.id).await?;
        if info.status != "active"
            || info.access_level > access.level
            || info.access_level != target.info.access_level
            || info.compartments != target.info.compartments
        {
            return Err(unavailable());
        }
    }
    Ok(())
}

#[utoipa::path(post, path="/v1.2/query", request_body=CollectionQuery, responses((status=200,body=CollectionQueryResponse),(status=403,description="query scope required"),(status=404,description="collection unavailable")), tag="answers")]
pub async fn query_collections(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    uid: Option<axum::Extension<crate::middleware::Uid>>,
    crate::rest::ProblemJson(req): crate::rest::ProblemJson<CollectionQuery>,
) -> Result<axum::response::Response, ApiError> {
    use axum::response::IntoResponse;
    let uid = crate::middleware::uid_or_anonymous(uid.as_ref());
    let access =
        crate::rest::data_plane_access(&state, &headers, &uid, munarium_access::SCOPE_QUERY)
            .await?;
    let filter = crate::metadata_filter::parse(
        req.filter.as_ref(),
        crate::metadata_filter::Scope::Governed,
    )?;
    let today = Utc::now().date_naive();
    let at = req
        .effective_on
        .as_deref()
        .map(|s| NaiveDate::parse_from_str(s, "%Y-%m-%d"))
        .transpose()
        .map_err(|_| KernelError::InvalidInput("invalid effective date".into()))?
        .unwrap_or(today);
    munarium_limits::Limit::QuestionBytes
        .check(req.question.len() as u64)
        .map_err(KernelError::InvalidInput)?;
    munarium_limits::Limit::QueryCollections
        .check(req.collections.len() as u64)
        .map_err(KernelError::InvalidInput)?;
    if req.question.trim().is_empty() || at > today {
        return Err(KernelError::InvalidInput(
            "invalid question, collection scope or future date".into(),
        )
        .into());
    }
    let retrieval = Arc::new(state.retrieval_for(&access.tenant_id)?.with_caller(&uid));
    let mut snapshots = Vec::new();
    let mut targets = Vec::new();
    let mut pools = Vec::new();
    let mut decisions_require_review = false;
    let mut query_policy: Option<QueryPolicy> = None;
    let mut seen = HashSet::new();
    let mut expansion = crate::vocabulary_api::Expansion::new(&req.question);
    for name in &req.collections {
        let info = governance_api::collection(&state, &access.tenant_id, name).await?;
        if info.status != "active" || !access.permits(info.access_level, &info.compartments) {
            return Err(KernelError::NotFound {
                kind: "collection",
                id: name.clone(),
            }
            .into());
        }
        if !seen.insert(info.id.clone()) {
            continue;
        }
        let policy = governance_api::load(&state, &access.tenant_id, &info.id).await?;
        let q = policy
            .as_ref()
            .map(|p| p.query.for_access_level(access.level))
            .unwrap_or_default();
        if !q.enabled {
            return Err(KernelError::NotFound {
                kind: "collection",
                id: name.clone(),
            }
            .into());
        }
        if at < today && access.level < q.historical_access_level {
            return Err(KernelError::Forbidden(
                "historical collection access requires additional clearance".into(),
            )
            .into());
        }
        if let Some(combined) = &mut query_policy {
            if combined.provider != q.provider || combined.tier != q.tier {
                return Err(KernelError::InvalidInput(
                    "selected collections use different answer providers or tiers".into(),
                )
                .into());
            }
            combined.allow_external_processing &= q.allow_external_processing;
            combined.max_passages = combined.max_passages.min(q.max_passages);
            combined.max_output_tokens = match (combined.max_output_tokens, q.max_output_tokens) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (a, b) => a.or(b),
            };
            combined.max_context_characters = combined
                .max_context_characters
                .min(q.max_context_characters);
            combined.retrieval_concurrency =
                combined.retrieval_concurrency.min(q.retrieval_concurrency);
        } else {
            query_policy = Some(q.clone());
        }
        expansion.separate_pool();
        let (vocabulary_revision, rules) =
            expansion.rules(&state, &access.tenant_id, &info.id).await?;
        let params = SearchParams {
            top_k: q.candidates_per_index,
            query_expansions: rules,
            ..Default::default()
        };
        let prepared = Arc::new(retrieval.prepare_query(&req.question, &params));
        let mut members = Vec::new();
        if let Some(policy) = &policy {
            match governance_api::governing(policy, at)? {
                None => decisions_require_review = true,
                Some(publications) => {
                    for publication in publications {
                        if !filter.publications.is_empty()
                            && !filter.publications.contains(&publication.id)
                        {
                            continue;
                        }
                        let member = governance_api::collection(
                            &state,
                            &access.tenant_id,
                            &publication.collection,
                        )
                        .await?;
                        if member.status != "active"
                            || member.access_level > info.access_level
                            || member.access_level > access.level
                        {
                            return Err(unavailable());
                        }
                        members.push(Target {
                            info: member,
                            parent: info.id.clone(),
                            publication: Some(publication.clone()),
                            lexical_domain: String::new(),
                        });
                    }
                }
            }
        } else if filter.publications.is_empty() {
            members.push(Target {
                info: info.clone(),
                parent: info.id.clone(),
                publication: None,
                lexical_domain: String::new(),
            });
        }
        targets.extend(members.clone());
        snapshots.push(Snapshot {
            info,
            policy,
            vocabulary_revision,
        });
        pools.push((members, prepared, q.retrieval_concurrency));
    }
    // The request's collection list is checked non-empty above, and every
    // authorized collection sets a policy; an empty set answers as that check
    // does rather than panicking (P15/R32).
    let Some(query_policy) = query_policy else {
        return Err(KernelError::InvalidInput(
            "invalid question, collection scope or future date".into(),
        )
        .into());
    };
    let certification = if at == today && !decisions_require_review {
        let members = snapshots.iter().map(|s| s.info.clone()).collect::<Vec<_>>();
        crate::certified::Question::prepare(
            &state,
            &access,
            &req.question,
            req.filter.as_ref(),
            &members,
            None,
        )
        .await
        .map(|q| q.comparing(req.multi_collection))
    } else {
        None
    };
    if let Some(q) = certification.as_ref().filter(|_| !req.decline_certified) {
        if let Some(crate::certified::Reused::Query(mut reply)) = q.reuse(&state, &access).await? {
            reply.filter = req.filter;
            let mut response = Json(*reply).into_response();
            response
                .extensions_mut()
                .insert(crate::interactions::InteractionMeta {
                    collection_ids: Some(q.collections.keys().cloned().collect()),
                    redact_response: true,
                    ..Default::default()
                });
            return Ok(response);
        }
    }
    crate::answers_api::preflight(
        &state,
        &access.tenant_id,
        &req.question,
        Some(&query_policy),
        decisions_require_review,
        req.multi_collection,
    )
    .await?;
    // Every pool prepares the request's question; the reranker scores
    // candidates against that original question.
    let rerank_query = pools.first().map(|(_, prepared, _)| prepared.clone());
    let mut results = Vec::new();
    let mut lexical_shortened = false;
    // One multi-collection read (IR-3): enrolled members' plans, one query
    // embedding per compatible group, and their stage receipts. Inert when
    // no member is enrolled.
    let read = munarium_retrieval::inference::FanOutRead::default();
    if !decisions_require_review {
        let pins: Vec<_> = pools
            .iter()
            .flat_map(|(members, prepared, _)| {
                members.iter().map(move |t| {
                    (
                        t.info.id.as_str(),
                        t.publication.as_ref().map(|p| p.index_version.as_str()),
                        prepared.as_ref(),
                    )
                })
            })
            .collect();
        retrieval.prepare_fan_out(&read, &pins).await;
        for (members, prepared, concurrency) in pools {
            for batch in members.chunks(concurrency.min(query_policy.retrieval_concurrency)) {
                recheck(&state, &headers, &uid, &snapshots, &[]).await?;
                let mut tasks = tokio::task::JoinSet::new();
                for mut target in batch.iter().cloned() {
                    let retrieval = retrieval.clone();
                    let prepared = prepared.clone();
                    let read = read.clone();
                    let mut documents = filter.documents.clone();
                    if let (Some(restriction), Some(publication)) =
                        (&mut documents, &target.publication)
                    {
                        restriction.publication = Some((
                            publication.source_id.clone(),
                            publication.source_content_hash.clone(),
                        ));
                    }
                    tasks.spawn(munarium_store_pg::search_deadline::inherit(async move {
                        let pin = target
                            .publication
                            .as_ref()
                            .map(|p| p.index_version.as_str());
                        let (mut result, execution) = retrieval
                            .search_documents(
                                &target.info.id,
                                &prepared,
                                pin,
                                Some(&read),
                                documents.as_ref(),
                            )
                            .await?;
                        let domain = execution.lexical_domain;
                        // BM25 depends on the corpus statistics of its index;
                        // separate indexes and different expanded queries are
                        // separate lexical comparability domains.
                        target.lexical_domain = if domain.starts_with("datastore/") {
                            format!(
                                "{}/{}/{}",
                                target.parent, domain, result.envelope.index_version
                            )
                        } else {
                            format!("{}/{domain}", target.parent)
                        };
                        if let Some(p) = &target.publication {
                            if result.envelope.index_version != p.index_version {
                                return Err(KernelError::Storage(
                                    "governed index pin mismatch".into(),
                                ));
                            }
                            result.hits.retain(|h| {
                                h.source_id == p.source_id
                                    && h.source_content_hash == p.source_content_hash
                            });
                        }
                        Ok::<_, KernelError>((target, result, execution.engine))
                    }));
                }
                while let Some(result) = tasks.join_next().await {
                    let (target, result, engine) = result.map_err(|_| {
                        KernelError::Storage("collection query worker failed".into())
                    })??;
                    if engine == "postgresql" && !lexical_shortened {
                        lexical_shortened = prepared.lexical.as_ref().is_some_and(|plan| {
                            crate::model_context::lexical_shortened(&plan.expanded)
                        });
                    }
                    results.push((target, result));
                }
            }
        }
    }
    // Stable order removes scheduling from ranking and citation identities.
    results.sort_by(|a, b| {
        (&a.0.parent, &a.0.info.id, &a.1.envelope.index_version).cmp(&(
            &b.0.parent,
            &b.0.info.id,
            &b.1.envelope.index_version,
        ))
    });
    let merged_inputs: Vec<_> = results
        .iter()
        .enumerate()
        .map(|(i, (t, r))| CollectionSearchResult {
            collection_id: t.info.id.clone(),
            collection_name: i.to_string(),
            result: r.clone(),
        })
        .collect();
    let domains = results
        .iter()
        .enumerate()
        .map(|(i, (t, _))| {
            (
                i.to_string(),
                (
                    t.lexical_domain.clone(),
                    format!(
                        "{}/{}",
                        t.parent,
                        munarium_retrieval::merge::LOCAL_VECTOR_DOMAIN
                    ),
                ),
            )
        })
        .collect();
    let mut hits = munarium_retrieval::merge::merge_hits_in_domains(
        &merged_inputs,
        results.iter().map(|(_, r)| r.hits.len()).sum(),
        60.0,
        &Default::default(),
        &domains,
    );
    // IR-3: rerank enrolled members in groups, each only within the fused
    // positions it holds, before passages are packed. A `require` group
    // whose stage cannot run refuses the query (I1).
    if let Some(prepared) = rerank_query.as_ref() {
        let refused = retrieval
            .rerank_merged(&read, prepared, &mut hits, &|pool: &String| {
                pool.parse::<usize>()
                    .ok()
                    .and_then(|i| results.get(i))
                    .map(|(t, _)| t.info.id.clone())
            })
            .await;
        if let Some(group) = refused.into_iter().next() {
            return Err(group.error.into());
        }
    }
    let receipts = read.receipts();
    let shortened_stages = crate::model_context::shortened_stages(lexical_shortened, &receipts);
    let stages: Vec<_> = receipts.iter().map(crate::rest::stage_dto).collect();
    let mut sources = Vec::new();
    let mut references = HashMap::new();
    let mut used = HashSet::new();
    let mut characters = 0;
    let mut selected_documents: HashMap<String, HashSet<String>> = HashMap::new();
    for (pool, hit) in hits {
        if sources.len() == query_policy.max_passages {
            break;
        }
        if hit.text.trim().is_empty()
            || !used.insert((
                hit.source_id.clone(),
                hit.source_content_hash.clone(),
                hit.text.clone(),
            ))
        {
            continue;
        }
        let cost = serde_json::to_string(&hit.text)
            .map_err(|_| KernelError::Storage("passage serialization failed".into()))?
            .len();
        if characters + cost > query_policy.max_context_characters {
            continue;
        }
        let (target, result) = pool
            .parse::<usize>()
            .ok()
            .and_then(|i| results.get(i))
            .ok_or_else(|| KernelError::Storage("retrieval provenance missing".into()))?;
        let collection = target.info.id.clone();
        characters += cost;
        let id = format!("p{}", sources.len() + 1);
        if let Some(p) = &target.publication {
            selected_documents
                .entry(target.parent.clone())
                .or_default()
                .insert(p.document_id.clone());
        }
        sources.push(AnswerSource {
            id: id.clone(),
            collection: collection.clone(),
            index_version: result.envelope.index_version.clone(),
            source_id: hit.source_id.clone(),
            source_path: hit.source_path.clone(),
            source_content_hash: hit.source_content_hash.clone(),
            text: hit.text,
        });
        references.insert(
            id.clone(),
            SourceReference {
                id,
                collection_id: collection,
                collection_name: target.info.name.clone(),
                index_version: result.envelope.index_version.clone(),
                source_id: hit.source_id,
                source_path: hit.source_path,
                source_content_hash: hit.source_content_hash,
                chunk_id: hit.chunk_id,
                metadata: hit.metadata,
                page: None,
                page_basis: None,
                page_missing: None,
                region: None,
                region_missing: None,
                regions: Vec::new(),
                parent_collection_id: target.publication.as_ref().map(|_| target.parent.clone()),
                publication_id: target.publication.as_ref().map(|p| p.id.clone()),
            },
        );
    }
    for snapshot in &snapshots {
        if let (Some(policy), Some(documents)) =
            (&snapshot.policy, selected_documents.get(&snapshot.info.id))
        {
            decisions_require_review |=
                governance_api::needs_amendment_review(policy, at, documents)?;
        }
    }
    recheck(&state, &headers, &uid, &snapshots, &targets).await?;
    let sent = certification.as_ref().map(|_| sources.clone());
    // The unit is the collection that the caller named. A governed one holds
    // each publication in a member of its own.
    let compare = req.multi_collection.then(|| {
        let names: HashMap<&str, &str> = snapshots
            .iter()
            .map(|s| (s.info.id.as_str(), s.info.name.as_str()))
            .collect();
        let searched: HashSet<&str> = results.iter().map(|(t, _)| t.parent.as_str()).collect();
        let mut not_searched: Vec<_> = snapshots
            .iter()
            .filter(|s| !searched.contains(s.info.id.as_str()))
            .map(|s| s.info.name.clone())
            .collect();
        not_searched.sort();
        crate::answers_api::Comparison {
            collections: references
                .values()
                .map(|r| {
                    let parent = r.parent_collection_id.as_ref().unwrap_or(&r.collection_id);
                    let name = names.get(parent.as_str()).copied();
                    (r.id.clone(), name.unwrap_or(&r.collection_name).to_owned())
                })
                .collect(),
            not_searched,
        }
    });
    let answer = if sources.is_empty() {
        let mut answer = no_answer(if decisions_require_review {
            "review"
        } else {
            "insufficient"
        });
        answer.multi_collection = compare.map(|c| c.report(&answer.content, &[], &[], &references));
        answer
    } else {
        crate::answers_api::compose_verified(
            &state,
            &access.tenant_id,
            AnswerRequest {
                question: req.question,
                sources,
                multi_collection: req.multi_collection,
                expected_provider: None,
                expected_model: None,
            },
            &references,
            Some(&query_policy),
            decisions_require_review,
            compare,
        )
        .await?
    };
    recheck(&state, &headers, &uid, &snapshots, &targets).await?;
    crate::answers_api::assert_versions_readable(&retrieval, &answer).await?;
    let reply = CollectionQueryResponse {
        certification: None,
        shortened_stages,
        vocabulary_truncated: expansion.truncated,
        documents_without_metadata_left_out: req.filter.as_ref().map(|_| true),
        filter: req.filter,
        answer,
        governance_revisions: snapshots
            .iter()
            .map(|s| {
                (
                    s.info.id.clone(),
                    s.policy.as_ref().map_or(0, |p| p.revision),
                )
            })
            .collect(),
        vocabulary_revisions: snapshots
            .iter()
            .map(|s| (s.info.id.clone(), s.vocabulary_revision))
            .collect(),
        effective_on: at.to_string(),
        execution: (!stages.is_empty())
            .then_some(munarium_api_types::ReadExecutionDto { version: 1, stages }),
    };
    if let (Some(q), Some(sources), Some(receipt)) =
        (certification, sent, reply.answer.model_context.as_ref())
    {
        // As for a turn, a report with a gap is no candidate for reuse.
        let complete = reply
            .answer
            .multi_collection
            .as_ref()
            .is_none_or(|m| !m.partial && m.unverified == 0);
        if complete && reply.answer.content.status == "supported" {
            if let Some(pins) =
                crate::certified::Pins::query(&sources, &references, receipt.passages_sent as usize)
            {
                if let Ok(value) = serde_json::to_value(&reply) {
                    let _ = q.save(&state, &access, value, pins).await;
                }
            }
        }
    }
    Ok(Json(reply).into_response())
}

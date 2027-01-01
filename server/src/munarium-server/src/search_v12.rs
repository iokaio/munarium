// SPDX-License-Identifier: Apache-2.0
//! Explicit vocabulary scope for applications with separately pinned file indexes.
use crate::{error::ApiError, state::AppState};
use axum::{extract::State, http::HeaderMap, Json};
use munarium_api_conv::Convert;
use munarium_core::{retrieval::SearchParams, KernelError};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use utoipa::ToSchema;

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct VocabularySearchRequest {
    /// Optional source_path_prefixes and media_types, with OR inside lists, an inclusive document_date range, and AND across fields.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(value_type=Option<Object>)]
    pub filter: Option<serde_json::Value>,
    pub query: String,
    pub collection: String,
    pub index_version: Option<String>,
    /// Defaults to the searched collection. A different vocabulary scope must
    /// independently be authorized; it never widens the searched file scope.
    pub vocabulary_collection: Option<String>,
    pub top_k: Option<u32>,
}
#[derive(Serialize, ToSchema)]
pub struct VocabularySearchResponse {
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
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub vocabulary_truncated: bool,
    #[serde(flatten)]
    pub result: munarium_api_types::SearchResponse,
    pub vocabulary_revision: i64,
    pub expanded_query: String,
}
#[utoipa::path(post,path="/v1.2/search",request_body=VocabularySearchRequest,responses((status=200,body=VocabularySearchResponse)),tag="retrieval")]
pub async fn search(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    uid: Option<axum::Extension<crate::middleware::Uid>>,
    crate::rest::ProblemJson(body): crate::rest::ProblemJson<VocabularySearchRequest>,
) -> Result<Json<VocabularySearchResponse>, ApiError> {
    let uid = crate::middleware::uid_or_anonymous(uid.as_ref());
    let access =
        crate::rest::data_plane_access(&state, &headers, &uid, munarium_access::SCOPE_QUERY)
            .await?;
    munarium_limits::Limit::QuestionBytes
        .check(body.query.len() as u64)
        .map_err(KernelError::InvalidInput)?;
    if body.query.trim().is_empty() {
        return Err(KernelError::InvalidInput("query must be nonempty".into()).into());
    }
    let retrieval = state.retrieval_for(&access.tenant_id)?.with_caller(&uid);
    let mut scopes = Vec::new();
    for name in [
        &body.collection,
        body.vocabulary_collection
            .as_ref()
            .unwrap_or(&body.collection),
    ] {
        let info = match retrieval.collection_by_id(name).await {
            Ok(c) => c,
            Err(KernelError::NotFound { .. }) => retrieval.collection_by_name(name).await?,
            Err(e) => return Err(e.into()),
        };
        if info.status != "active" || !access.permits(info.access_level, &info.compartments) {
            return Err(KernelError::NotFound {
                kind: "collection",
                id: name.clone(),
            }
            .into());
        }
        scopes.push(info);
    }
    let filter = crate::metadata_filter::parse(
        body.filter.as_ref(),
        crate::metadata_filter::Scope::Documents,
    )?;
    let mut expansion = crate::vocabulary_api::Expansion::new(&body.query);
    let (vocabulary_revision, rules) = expansion
        .rules(&state, &access.tenant_id, &scopes[1].id)
        .await?;
    let params = SearchParams {
        top_k: crate::limit_notice::search_top_k(body.top_k),
        query_expansions: rules,
        ..Default::default()
    };
    let expanded_query = munarium_retrieval::expand_query(&body.query, &params.query_expansions);
    let prepared = retrieval.prepare_query(&body.query, &params);
    let (result, execution) = retrieval
        .search_documents(
            &scopes[0].id,
            &prepared,
            body.index_version.as_deref(),
            None,
            filter.documents.as_ref(),
        )
        .await?;
    Ok(Json(VocabularySearchResponse {
        shortened_stages: crate::model_context::shortened_stages(
            execution.engine == "postgresql"
                && crate::model_context::lexical_shortened(&expanded_query),
            &execution.stages,
        ),
        vocabulary_truncated: expansion.truncated,
        documents_without_metadata_left_out: body.filter.as_ref().map(|_| true),
        filter: body.filter,
        result: result.convert(),
        vocabulary_revision,
        expanded_query,
    }))
}

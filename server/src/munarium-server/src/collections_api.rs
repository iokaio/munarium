// SPDX-License-Identifier: Apache-2.0
//! Collections API: create/list/get. Deliberately NO delete route —
//! collections retire softly (the removal lifecycle) and physical deletion of index
//! data is the DBA's manual runbook (docs/ops/index-deletion-runbook.md).

use crate::error::ApiError;
use crate::state::AppState;
use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::Json;
use munarium_api_types as dto;
use munarium_core::{KernelError, Result};
use munarium_store_pg::collections;
use std::sync::Arc;

type ApiResult<T> = std::result::Result<T, ApiError>;

fn collection_dto(listed: munarium_retrieval::ListedCollection) -> dto::CollectionDto {
    let munarium_retrieval::ListedCollection {
        info,
        source_count,
        active_index,
    } = listed;
    dto::CollectionDto {
        id: info.id,
        name: info.name,
        shape_ref: info.shape_ref,
        access_level: info.access_level,
        compartments: info.compartments,
        status: info.status,
        description: info.description,
        created_at: info.created_at,
        source_count,
        active_index,
    }
}

pub async fn op_create_collection(
    state: &AppState,
    tenant_id: &str,
    req: dto::CreateCollectionRequest,
) -> Result<dto::CollectionDto> {
    // The shape must exist before a collection binds to it.
    state.ensure_shapes_loaded(tenant_id).await?;
    if state.shapes.get(tenant_id, &req.shape_ref).is_none() {
        return Err(KernelError::NotFound {
            kind: "shape",
            id: req.shape_ref.clone(),
        });
    }
    let retrieval = state.retrieval_for(tenant_id)?;
    let info = retrieval
        .ensure_collection(
            req.name.trim(),
            &req.shape_ref,
            req.access_level,
            &req.compartments,
            req.description.as_deref(),
        )
        .await?;
    Ok(collection_dto(munarium_retrieval::ListedCollection {
        source_count: retrieval.collection_source_count(&info.id).await?,
        active_index: retrieval.active_collection_index(&info.id).await?,
        info,
    }))
}

pub async fn op_list_collections(
    state: &AppState,
    tenant_id: &str,
) -> Result<Vec<dto::CollectionDto>> {
    let listed = state.retrieval_for(tenant_id)?.listed_collections().await?;
    Ok(listed.into_iter().map(collection_dto).collect())
}

pub async fn op_get_collection(
    state: &AppState,
    tenant_id: &str,
    id_or_name: &str,
) -> Result<dto::CollectionDto> {
    let named = state
        .retrieval_for(tenant_id)?
        .referenced_collections(&[id_or_name])
        .await?;
    // The collection with this id comes before the one with this name.
    named
        .into_iter()
        .max_by_key(|c| c.info.id == id_or_name)
        .map(collection_dto)
        .ok_or_else(|| KernelError::NotFound {
            kind: "collection",
            id: id_or_name.to_string(),
        })
}

/// Index versions on the collection page of the console.
pub const INDEX_VERSIONS_SHOWN: i64 = 50;

/// The newest `INDEX_VERSIONS_SHOWN`, or only `version`.
pub async fn op_collection_indexes(
    state: &AppState,
    tenant_id: &str,
    collection_id: &str,
    version: Option<&str>,
) -> Result<Vec<collections::IndexVersion>> {
    let pool = crate::runbooks_api::pool(state)?;
    collections::index_versions(
        pool,
        tenant_id,
        collection_id,
        version,
        INDEX_VERSIONS_SHOWN,
    )
    .await
}

// ---------------------------------------------------------------------------
// REST handlers
// ---------------------------------------------------------------------------

/// POST /v1/collections
#[utoipa::path(
    post,
    path = "/v1/collections",
    tag = "collections",
    request_body = dto::CreateCollectionRequest,
    responses(
        (status = 200, description = "collection created or updated (idempotent by name)", body = dto::CollectionDto),
        (status = 400, description = "invalid input / shape mismatch"),
        (status = 404, description = "shape_ref not published")
    )
)]
pub async fn create_collection(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    crate::rest::ProblemJson(req): crate::rest::ProblemJson<dto::CreateCollectionRequest>,
) -> ApiResult<Json<dto::CollectionDto>> {
    let ctx = crate::rest::auth_ctx(&state, &headers)?;
    ctx.require_rw()?;
    Ok(Json(
        op_create_collection(&state, &ctx.tenant_id, req).await?,
    ))
}

/// GET /v1/collections
#[utoipa::path(
    get,
    path = "/v1/collections",
    tag = "collections",
    responses((status = 200, description = "all collections with access requirements", body = dto::CollectionsResponse))
)]
pub async fn list_collections(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> ApiResult<axum::response::Response> {
    let ctx = crate::rest::auth_ctx(&state, &headers)?;
    let reply = dto::CollectionsResponse {
        collections: op_list_collections(&state, &ctx.tenant_id).await?,
    };
    state.memory.json(&reply, crate::body_budget::WHOLE)
}

/// GET /v1/collections/{id}
#[utoipa::path(
    get,
    path = "/v1/collections/{id}",
    tag = "collections",
    params(("id" = String, Path, description = "collection id (col-…) or tenant-unique name")),
    responses(
        (status = 200, description = "collection detail", body = dto::CollectionDto),
        (status = 404, description = "unknown collection")
    )
)]
pub async fn get_collection(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult<Json<dto::CollectionDto>> {
    let ctx = crate::rest::auth_ctx(&state, &headers)?;
    Ok(Json(op_get_collection(&state, &ctx.tenant_id, &id).await?))
}

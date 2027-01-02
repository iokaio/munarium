// SPDX-License-Identifier: Apache-2.0
use crate::{
    error::ApiError,
    rest::{auth_ctx, ProblemJson},
    runbooks_api::pool,
    state::AppState,
};
use axum::{
    extract::{Query, State},
    http::HeaderMap,
    Json,
};
use munarium_api_types as dto;
use munarium_store_pg::source_retention::{self, Retention};
use std::sync::Arc;

#[cfg(test)]
#[path = "source_retention_tests.rs"]
mod tests;

/// Records on one page.
const PAGE: usize = 100;

fn record(state: Retention) -> dto::SourceRetentionRecord {
    dto::SourceRetentionRecord {
        source_id: state.source_id,
        path: state.path,
        denied: state.denied,
        hold: state.hold,
        cleanup_state: state.cleanup_state,
        cleanup_blocked: state.cleanup_blocked,
        updated_at: state.updated_at.to_rfc3339(),
    }
}

#[utoipa::path(post, path="/v1/source-retention", request_body=dto::SourceRetentionRequest, responses((status=200,body=dto::SourceRetentionRecord)), tag="retention")]
pub async fn change_source_retention(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    ProblemJson(request): ProblemJson<dto::SourceRetentionRequest>,
) -> Result<Json<dto::SourceRetentionRecord>, ApiError> {
    let ctx = auth_ctx(&state, &headers)?;
    match request.action.as_str() {
        "deny" => crate::dashboard::approvals::guard(&state, "source.retention.deny")?,
        "deny-and-erase-pg-original" => {
            crate::dashboard::approvals::guard(&state, "source.retention.erase")?
        }
        _ => {}
    }
    ctx.require_mgmt()?;
    let pool = pool(&state)?;
    source_retention::change(pool, &ctx.tenant_id, &request.path, &request.action).await?;
    let state = source_retention::state_of(pool, &ctx.tenant_id, &request.path).await?;
    Ok(Json(record(state)))
}

#[derive(serde::Deserialize)]
pub struct ListQuery {
    after: Option<String>,
}
#[utoipa::path(get, path="/v1/source-retention", params(("after"=Option<String>, Query, description="Last source_id from the previous page")), responses((status=200,body=dto::SourceRetentionList)), tag="retention")]
pub async fn list_source_retention(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(query): Query<ListQuery>,
) -> Result<axum::response::Response, ApiError> {
    let ctx = auth_ctx(&state, &headers)?;
    ctx.require_mgmt()?;
    let after = query.after.unwrap_or_default();
    let states =
        source_retention::list(pool(&state)?, &ctx.tenant_id, &after, PAGE as i64 + 1).await?;
    let more = states.len() > PAGE;
    let records: Vec<_> = states.into_iter().take(PAGE).map(record).collect();
    let next = if more {
        records.last().map(|r| r.source_id.clone())
    } else {
        None
    };
    let reply = dto::SourceRetentionList { records, next };
    state.memory.json(&reply, crate::body_budget::WHOLE)
}

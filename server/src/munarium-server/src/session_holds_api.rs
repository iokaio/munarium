// SPDX-License-Identifier: Apache-2.0
//! Holds that keep the turns of a session beyond the retention.
use crate::{
    error::ApiError,
    middleware::{uid_or_anonymous, Uid},
    rest::{auth_ctx, ProblemJson},
    runbooks_api::pool,
    state::AppState,
};
use axum::{
    extract::{Query, State},
    http::HeaderMap,
    Extension, Json,
};
use munarium_api_types as dto;
use munarium_core::KernelError;
use munarium_store_pg::session_removal::{self, Hold};
use std::sync::Arc;

#[cfg(test)]
#[path = "session_holds_tests.rs"]
mod tests;

/// Holds on one page.
const PAGE: usize = 100;

fn record(hold: Hold) -> dto::SessionHoldRecord {
    dto::SessionHoldRecord {
        session_id: hold.session_id,
        reason: hold.reason,
        set_by: hold.set_by,
        set_at: hold.set_at.to_rfc3339(),
        end_reason: hold.end_reason,
        ended_by: hold.ended_by,
        ended_at: hold.ended_at.map(|at| at.to_rfc3339()),
    }
}

/// POST /v1/session-holds
#[utoipa::path(post, path = "/v1/session-holds", request_body = dto::SessionHoldRequest,
    responses((status = 200, body = dto::SessionHoldRecord),
              (status = 404, description = "unknown session, or no hold to end"),
              (status = 410, description = "the turns are already removed")), tag = "retention")]
pub async fn change_session_hold(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    uid: Option<Extension<Uid>>,
    ProblemJson(request): ProblemJson<dto::SessionHoldRequest>,
) -> Result<Json<dto::SessionHoldRecord>, ApiError> {
    let ctx = auth_ctx(&state, &headers)?;
    ctx.require_mgmt()?;
    let (pool, tenant) = (pool(&state)?, &ctx.tenant_id);
    let actor = uid_or_anonymous(uid.as_ref());
    let reason = request.reason.trim();
    if reason.is_empty() {
        return Err(KernelError::InvalidInput("a hold needs a reason".into()).into());
    }
    let session = &request.session_id;
    let hold = match request.action.as_str() {
        "set" => session_removal::hold(pool, tenant, session, reason, &actor).await?,
        "end" => session_removal::end_hold(pool, tenant, session, reason, &actor).await?,
        _ => return Err(KernelError::InvalidInput("action must be set or end".into()).into()),
    };
    Ok(Json(record(hold)))
}

#[derive(serde::Deserialize)]
pub struct ListQuery {
    session_id: Option<String>,
    after: Option<String>,
}

/// GET /v1/session-holds
#[utoipa::path(get, path = "/v1/session-holds",
    params(("session_id" = Option<String>, Query, description = "All holds of this session, ended ones too. Without it, the active holds of the tenant"),
           ("after" = Option<String>, Query, description = "Last session_id from the previous page")),
    responses((status = 200, body = dto::SessionHoldList)), tag = "retention")]
pub async fn list_session_holds(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(query): Query<ListQuery>,
) -> Result<Json<dto::SessionHoldList>, ApiError> {
    let ctx = auth_ctx(&state, &headers)?;
    ctx.require_mgmt()?;
    let (pool, tenant) = (pool(&state)?, &ctx.tenant_id);
    if let Some(session) = query.session_id {
        let holds = session_removal::history(pool, tenant, &session).await?;
        let holds = holds.into_iter().map(record).collect();
        return Ok(Json(dto::SessionHoldList { holds, next: None }));
    }
    let after = query.after.unwrap_or_default();
    let mut holds = session_removal::active(pool, tenant, &after, PAGE as i64 + 1).await?;
    let more = holds.len() > PAGE;
    holds.truncate(PAGE);
    let next = holds
        .last()
        .filter(|_| more)
        .map(|hold| hold.session_id.clone());
    let holds = holds.into_iter().map(record).collect();
    Ok(Json(dto::SessionHoldList { holds, next }))
}

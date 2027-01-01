// SPDX-License-Identifier: Apache-2.0
//! The management plane: capability-token issuance.
//!
//! POST /v1/access-tokens is callable only with a `mgmt` static token — the
//! API-management layer exchanges its long-lived credential for short-lived,
//! least-privilege JWTs it forwards to data-plane callers. Every issuance is
//! audited in access_tokens (jti + claims; never the token material).

use crate::error::ApiError;
use crate::state::AppState;
use axum::extract::State;
use axum::http::HeaderMap;
use axum::Json;
use munarium_api_types as dto;
use std::sync::Arc;

type ApiResult<T> = std::result::Result<T, ApiError>;

/// POST /v1/access-tokens
#[utoipa::path(
    post,
    path = "/v1/access-tokens",
    tag = "access-tokens",
    request_body = dto::IssueTokenRequest,
    responses(
        (status = 200, description = "capability token minted", body = dto::IssueTokenResponse),
        (status = 400, description = "invalid request or no signing key configured"),
        (status = 403, description = "caller is not the management plane (mgmt role required)")
    )
)]
pub async fn issue_access_token(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    uid: Option<axum::Extension<crate::middleware::Uid>>,
    crate::rest::ProblemJson(req): crate::rest::ProblemJson<dto::IssueTokenRequest>,
) -> ApiResult<axum::response::Response> {
    use axum::response::IntoResponse;
    let ctx = crate::rest::auth_ctx(&state, &headers)?;
    crate::dashboard::approvals::guard(&state, "token.issue")?;
    ctx.require_mgmt()?;
    let issued_by = crate::middleware::uid_or_anonymous(uid.as_ref());
    let resp = state.tokens.issue(&issued_by, &ctx.tenant_id, req).await?;
    // The response carries the signed JWT — flag it so the capture middleware
    // stores a redaction marker, never the token material (the issuance audit
    // in access_tokens keeps jti + claims only).
    let mut response = Json(resp).into_response();
    response
        .extensions_mut()
        .insert(crate::interactions::InteractionMeta {
            redact_response: true,
            ..Default::default()
        });
    Ok(response)
}

// SPDX-License-Identifier: Apache-2.0
//! Opt-in pre-execution command claims. A lost outcome is unresolved, not a
//! lease expiry or permission to repeat an effect. This is not an atomic
//! transaction spanning an arbitrary command and its response receipt.
use crate::{error::ApiError, state::AppState};
use axum::{
    extract::{Query, State},
    http::HeaderMap,
    Json,
};
use munarium_api_types as dto;
use munarium_core::{KernelError, Result};
use munarium_store_pg::command_receipts::{self as receipts, Claim, Command};
use std::sync::Arc;

#[cfg(test)]
#[path = "command_recovery_tests.rs"]
mod tests;

pub(crate) enum Admission {
    Legacy,
    Claimed,
    Replay(String),
}

pub(crate) fn unresolved() -> KernelError {
    KernelError::InvalidInput(format!("{}the command is in progress or may have executed; inspect its outcome before authorizing a new key", crate::error::COMMAND_UNRESOLVED_PREFIX))
}

pub(crate) async fn begin(
    state: &AppState,
    tenant: &str,
    key: &str,
    operation: &str,
    hash: &str,
) -> Result<Admission> {
    let Some(pool) = state.pg_pool() else {
        return Ok(Admission::Legacy);
    };
    if !receipts::enabled(pool, tenant).await? {
        return Ok(Admission::Legacy);
    }
    if key.is_empty() || key.len() > 256 {
        return Err(KernelError::InvalidInput(
            "guarded command keys must be 1-256 bytes".into(),
        ));
    }
    let command = Command {
        tenant,
        key,
        operation,
        hash,
    };
    match command.claim(pool).await? {
        Claim::New => {}
        Claim::Completed(body) => return Ok(Admission::Replay(body)),
        Claim::Unresolved => return Err(unresolved()),
    }
    #[cfg(test)]
    crate::crash_recovery::barrier("command_claimed");
    Ok(Admission::Claimed)
}

pub(crate) async fn finish(
    state: &AppState,
    tenant: &str,
    key: &str,
    operation: &str,
    hash: &str,
    body: &str,
) -> Result<()> {
    #[cfg(test)]
    crate::crash_recovery::receipt_barrier(hash, body);
    let pool = crate::runbooks_api::pool(state)?;
    let command = Command {
        tenant,
        key,
        operation,
        hash,
    };
    if !command.complete(pool, body).await? {
        return Err(unresolved());
    }
    #[cfg(test)]
    crate::crash_recovery::barrier("receipt_persisted");
    Ok(())
}

#[utoipa::path(get, operation_id="command_recovery_policy", path="/v1/command-recovery", responses((status=200, body=dto::CommandRecoveryPolicy)), tag="command")]
pub async fn policy(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> std::result::Result<Json<dto::CommandRecoveryPolicy>, ApiError> {
    let ctx = crate::rest::auth_ctx(&state, &headers)?;
    ctx.require_mgmt()?;
    let pool = crate::runbooks_api::pool(&state)?;
    let enabled = receipts::enabled(pool, &ctx.tenant_id).await?;
    Ok(Json(dto::CommandRecoveryPolicy {
        mode: if enabled { "guarded-v1" } else { "legacy" }.into(),
    }))
}

#[utoipa::path(post, operation_id="enable_command_recovery", path="/v1/command-recovery", request_body=dto::CommandRecoveryPolicy, responses((status=200, body=dto::CommandRecoveryPolicy)), tag="command")]
pub async fn enable(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    crate::rest::ProblemJson(request): crate::rest::ProblemJson<dto::CommandRecoveryPolicy>,
) -> std::result::Result<Json<dto::CommandRecoveryPolicy>, ApiError> {
    let ctx = crate::rest::auth_ctx(&state, &headers)?;
    ctx.require_mgmt()?;
    if request.mode != "guarded-v1" {
        return Err(KernelError::InvalidInput(
            "only guarded-v1 activation is supported; drain command writers before activation"
                .into(),
        )
        .into());
    }
    receipts::enable(crate::runbooks_api::pool(&state)?, &ctx.tenant_id).await?;
    Ok(Json(request))
}

#[derive(serde::Deserialize)]
pub struct ReceiptQuery {
    key: String,
}

#[utoipa::path(get, operation_id="command_recovery_receipt", path="/v1/command-recovery/receipt", params(("key"=String, Query, description="Original command idempotency key")), responses((status=200, body=dto::CommandRecoveryReceipt)), tag="command")]
pub async fn receipt(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(query): Query<ReceiptQuery>,
) -> std::result::Result<Json<dto::CommandRecoveryReceipt>, ApiError> {
    let ctx = crate::rest::auth_ctx(&state, &headers)?;
    ctx.require_mgmt()?;
    let pool = crate::runbooks_api::pool(&state)?;
    let receipt = receipts::find(pool, &ctx.tenant_id, &query.key)
        .await?
        .ok_or_else(|| KernelError::NotFound {
            kind: "command-receipt",
            id: query.key.clone(),
        })?;
    Ok(Json(dto::CommandRecoveryReceipt {
        key: query.key,
        operation: receipt.operation,
        state: receipt.state,
        created_at: receipt.created_at.to_rfc3339(),
        completed_at: receipt.completed_at.map(|t| t.to_rfc3339()),
    }))
}

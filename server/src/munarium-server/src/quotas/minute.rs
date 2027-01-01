// SPDX-License-Identifier: Apache-2.0
//! An issued block belongs to a single replica, tenant, subject, policy
//! revision and database minute. Lose the block on uncertainty, never reissue it.
use super::{database, storage, Quotas, MINUTE};
use crate::{
    error::ApiError,
    state::{AppState, Principal},
};
use axum::{
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use munarium_core::{KernelError, Result};
use munarium_store_pg::quota::Held;
use sqlx::PgConnection;
use std::collections::HashMap;
use std::hash::{BuildHasher, RandomState};
use tokio::sync::Mutex;

#[derive(Debug)]
pub(crate) enum Refusal {
    Failure(ApiError),
    Limit(&'static str, u64),
}
impl From<crate::error::CustomError> for Refusal {
    fn from(e: crate::error::CustomError) -> Self {
        Self::Failure(e.into())
    }
}
impl From<KernelError> for Refusal {
    fn from(e: KernelError) -> Self {
        Self::Failure(e.into())
    }
}

impl IntoResponse for Refusal {
    fn into_response(self) -> Response {
        match self {
            Self::Failure(error) => error.into_response(),
            Self::Limit(name, wait) => {
                let repeat = name == MINUTE;
                match name {
                    super::DAY => munarium_limits::Limit::QuotaDay,
                    super::STORED => munarium_limits::Limit::QuotaStored,
                    _ => munarium_limits::Limit::QuotaRequests,
                }
                .record();
                let mut response=(StatusCode::TOO_MANY_REQUESTS,Json(serde_json::json!({
                    "type":"https://munarium.ioka.io/problems/quota-exceeded",
                    "status":429,"title":"Quota exceeded","detail":format!("{name} quota exceeded"),
                    "quota":name,"retryable":repeat,"retry_action":if repeat{"repeat"}else{"retry_later"},
                }))).into_response();
                response.headers_mut().insert(
                    header::CONTENT_TYPE,
                    header::HeaderValue::from_static("application/problem+json"),
                );
                response
                    .headers_mut()
                    .insert(header::RETRY_AFTER, wait.into());
                response
            }
        }
    }
}
impl Refusal {
    pub(crate) async fn status(self) -> tonic::Status {
        crate::grpc_api::response_status(self.into_response()).await
    }
}

type Balances = HashMap<(String, String), Held>;

#[derive(Default)]
pub(super) struct Cache {
    hash: RandomState,
    stripes: [Mutex<Balances>; 32],
}

#[derive(sqlx::FromRow)]
struct Policy {
    application_id: String,
    revision: i64,
    minute: i64,
}

impl Policy {
    fn unspent(&self, cache: &Balances, tenant: &str) -> i64 {
        cache
            .get(&(tenant.to_owned(), self.application_id.clone()))
            .filter(|b| b.minute == self.minute && b.revision == self.revision)
            .map_or(0, |b| b.left)
    }
}

async fn policies(db: &mut PgConnection, tenant: &str, app: &str) -> Result<Vec<Policy>> {
    sqlx::query_as(
        "SELECT application_id,revision,
        floor(extract(epoch FROM statement_timestamp()))::bigint/60 AS minute
        FROM quota_policies WHERE tenant_id=$1 AND application_id IN ('',$2)
        AND quota=$3 AND ceiling IS NOT NULL ORDER BY application_id",
    )
    .bind(tenant)
    .bind(app)
    .bind(MINUTE)
    .fetch_all(db)
    .await
    .map_err(storage)
}

fn refill_error(error: sqlx::Error) -> KernelError {
    const CLOCK: &str = "quota clock moved backwards";
    if error
        .as_database_error()
        .is_some_and(|e| e.message() == CLOCK)
    {
        return KernelError::Storage(CLOCK.into());
    }
    storage(error)
}

type Decision = std::result::Result<(), Refusal>;

impl Quotas {
    pub(crate) fn enabled(&self) -> bool {
        self.operators.get().is_some_and(|o| !o.is_empty())
    }

    pub(crate) async fn charge(&self, state: &AppState, tenant: &str, app: &str) -> Decision {
        if !self.enabled() && state.fleet.in_contact() {
            return Ok(());
        }
        let stripe = self.cache.hash.hash_one(tenant) as usize % self.cache.stripes.len();
        let mut cache = self.cache.stripes[stripe].lock().await;
        let pool = database(state)?;
        let mut db = crate::waits::DATABASE
            .checkout(pool)
            .await
            .map_err(storage)?;
        let mut rows = policies(&mut db, tenant, app).await?;
        if rows.is_empty() {
            return Ok(());
        }
        let mut new = Vec::new();
        if rows.iter().any(|p| p.unspent(&cache, tenant) == 0) {
            let held = |app: &str| cache.get(&(tenant.to_owned(), app.to_owned())).copied();
            let refills =
                munarium_store_pg::quota::refill(&mut db, tenant, app, held(""), held(app))
                    .await
                    .map_err(refill_error)?;
            // A waiter can cross a minute boundary or a configuration change.
            // These rows replace the policies read before the wait.
            rows.clear();
            for refill in refills {
                if refill.refused {
                    return Err(Refusal::Limit(MINUTE, (60 - refill.seconds % 60) as u64));
                }
                if refill.granted > 0 {
                    new.push((
                        refill.application_id.clone(),
                        Held {
                            minute: refill.minute,
                            revision: refill.revision,
                            left: refill.granted,
                        },
                    ));
                }
                rows.push(Policy {
                    application_id: refill.application_id,
                    revision: refill.revision,
                    minute: refill.minute,
                });
            }
        }
        // Evict before inserting, while preserving both subjects of this call.
        if cache.len() + new.len() > 1024 {
            cache.retain(|(t, a), _| t == tenant && (a.is_empty() || a == app));
        }
        for (subject, held) in new {
            cache.insert((tenant.to_owned(), subject), held);
        }
        for row in rows {
            let b = cache
                .get_mut(&(tenant.to_owned(), row.application_id))
                .ok_or_else(|| KernelError::Storage("quota balance unavailable".into()))?;
            b.left -= 1;
        }
        Ok(())
    }
}

pub(crate) async fn principal(state: &AppState, headers: &HeaderMap) -> Decision {
    if !super::counting(state) {
        return Ok(());
    }
    let (tenant, app) = identity(state, headers).await?;
    state.quotas.charge(state, &tenant, &app).await
}

pub(super) async fn identity(
    state: &AppState,
    headers: &HeaderMap,
) -> std::result::Result<(String, String), Refusal> {
    let principal = state
        .authenticate_principal(crate::rest::bearer(headers))
        .map_err(|e| Refusal::Failure(crate::rest::promote_auth_error(e)))?;
    let app = match &principal {
        Principal::Access(a) if crate::applications::is_application_token(&a.jti) => {
            state
                .check_revocation(a)
                .await
                .map_err(|e| Refusal::Failure(crate::rest::promote_auth_error(e)))?;
            sqlx::query_scalar::<_,String>("SELECT application_id FROM access_tokens WHERE tenant_id=$1 AND jti=$2 AND application_id IS NOT NULL")
                .bind(&a.tenant_id).bind(&a.jti).fetch_one(database(state)?).await.map_err(storage)?
        }
        _ => String::new(),
    };
    Ok((principal.tenant_id().to_string(), app))
}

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
use munarium_store_pg::quota::{Held, Refill};
use sqlx::PgConnection;
use std::collections::HashMap;
use std::hash::{BuildHasher, RandomState};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};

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

#[derive(Clone, Copy)]
struct Balance {
    held: Held,
    /// The policy has issued all of this minute. Issued units never come
    /// back, so this stays true for its minute and revision.
    exhausted: bool,
}

enum Spent {
    Yes,
    /// The policies have to be asked for more.
    No,
    /// Seconds until the next minute.
    Refused(u64),
}

#[derive(Default)]
struct Balances {
    /// By tenant and application.
    held: HashMap<(String, String), Balance>,
    /// The refill of a tenant that runs or has others waiting for it.
    refills: HashMap<String, Weak<tokio::sync::Mutex<()>>>,
}

impl Balances {
    fn make_room(&mut self, new: usize, keep: impl Fn(&(String, String)) -> bool) {
        if self.held.len() + new > 1024 {
            self.held.retain(|subject, _| keep(subject));
        }
    }
}

fn until_next(seconds: i64) -> u64 {
    (60 - seconds % 60) as u64
}

/// The locks of the stripes are never held across a wait.
#[derive(Default)]
pub(super) struct Cache {
    hash: RandomState,
    stripes: [Mutex<Balances>; 32],
}

impl Cache {
    fn of(&self, tenant: &str) -> MutexGuard<'_, Balances> {
        let stripe = self.hash.hash_one(tenant) as usize % self.stripes.len();
        self.stripes[stripe]
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Uses one unit of each policy, or none if one of them has no unit left.
    fn spend(&self, tenant: &str, policies: &[Policy]) -> Spent {
        let mut balances = self.of(tenant);
        let mut spent = Spent::Yes;
        for policy in policies {
            match policy.balance(&balances.held, tenant) {
                Some(b) if b.held.left > 0 => {}
                Some(b) if b.exhausted => return Spent::Refused(until_next(policy.seconds)),
                _ => spent = Spent::No,
            }
        }
        if let Spent::Yes = spent {
            for policy in policies {
                let subject = (tenant.to_owned(), policy.application_id.clone());
                if let Some(balance) = balances.held.get_mut(&subject) {
                    balance.held.left -= 1;
                }
            }
        }
        spent
    }

    /// Remembers that a policy has issued all of its minute.
    fn exhaust(&self, tenant: &str, refused: &Refill) {
        let mut balances = self.of(tenant);
        balances.make_room(1, |(t, _)| t == tenant);
        balances.held.insert(
            (tenant.to_owned(), refused.application_id.clone()),
            Balance {
                held: Held {
                    minute: refused.minute,
                    revision: refused.revision,
                    left: 0,
                },
                exhausted: true,
            },
        );
    }

    /// A refill draws for the tenant too, so a tenant has one at a time.
    fn refill(&self, tenant: &str) -> Arc<tokio::sync::Mutex<()>> {
        let refills = &mut self.of(tenant).refills;
        if let Some(present) = refills.get(tenant).and_then(Weak::upgrade) {
            return present;
        }
        refills.retain(|_, refill| refill.strong_count() > 0);
        let refill = Arc::default();
        refills.insert(tenant.to_owned(), Arc::downgrade(&refill));
        refill
    }

    /// Takes one unit where there is one, before the refill. Otherwise other
    /// requests could use the last one while the refill runs.
    fn reserve<'a>(&'a self, tenant: &'a str, app: &str) -> Reserved<'a> {
        let mut balances = self.of(tenant);
        let mut units = Vec::new();
        for subject in ["", app] {
            if units.iter().any(|(taken, _)| taken == subject) {
                continue;
            }
            let balance = balances
                .held
                .get_mut(&(tenant.to_owned(), subject.to_owned()));
            if let Some(held) = balance.map(|b| &mut b.held).filter(|held| held.left > 0) {
                held.left -= 1;
                units.push((subject.to_owned(), Held { left: 1, ..*held }));
            }
        }
        Reserved {
            cache: self,
            tenant,
            units,
        }
    }
}

/// Units taken before a refill. They go back if it is refused, fails or its
/// caller leaves.
struct Reserved<'a> {
    cache: &'a Cache,
    tenant: &'a str,
    units: Vec<(String, Held)>,
}

impl Reserved<'_> {
    fn held(&self, app: &str) -> Option<Held> {
        let unit = self.units.iter().find(|(subject, _)| subject == app);
        unit.map(|(_, held)| *held)
    }

    /// Keeps what the refill granted, less one unit of each for this request.
    fn spend(mut self, app: &str, refills: Vec<Refill>) -> Result<()> {
        if refills
            .iter()
            .any(|r| r.granted == 0 && self.held(&r.application_id).is_none())
        {
            return Err(KernelError::Storage("quota balance unavailable".into()));
        }
        self.units.clear();
        let mut balances = self.cache.of(self.tenant);
        // Evict before inserting, while preserving both subjects of this call.
        balances.make_room(refills.len(), |(t, a)| {
            t == self.tenant && (a.is_empty() || a == app)
        });
        for refill in refills.into_iter().filter(|r| r.granted > 0) {
            let mut granted = Balance {
                held: Held {
                    minute: refill.minute,
                    revision: refill.revision,
                    left: refill.granted - 1,
                },
                exhausted: false,
            };
            let subject = (self.tenant.to_owned(), refill.application_id);
            if let Some(Balance { held, .. }) = balances.held.get(&subject) {
                if (held.minute, held.revision) == (refill.minute, refill.revision) {
                    granted.held.left += held.left;
                }
            }
            balances.held.insert(subject, granted);
        }
        Ok(())
    }
}

impl Drop for Reserved<'_> {
    fn drop(&mut self) {
        if self.units.is_empty() {
            return;
        }
        let mut balances = self.cache.of(self.tenant);
        for (subject, unit) in self.units.drain(..) {
            let balance = balances.held.get_mut(&(self.tenant.to_owned(), subject));
            if let Some(Balance { held, .. }) = balance {
                if (held.minute, held.revision) == (unit.minute, unit.revision) {
                    held.left += 1;
                }
            }
        }
    }
}

#[derive(sqlx::FromRow)]
struct Policy {
    application_id: String,
    revision: i64,
    /// The time of the database at this read.
    seconds: i64,
}

impl Policy {
    fn balance<'a>(
        &self,
        held: &'a HashMap<(String, String), Balance>,
        tenant: &str,
    ) -> Option<&'a Balance> {
        held.get(&(tenant.to_owned(), self.application_id.clone()))
            .filter(|b| (b.held.minute, b.held.revision) == (self.seconds / 60, self.revision))
    }
}

async fn policies(db: &mut PgConnection, tenant: &str, app: &str) -> Result<Vec<Policy>> {
    sqlx::query_as(
        "SELECT application_id,revision,
        floor(extract(epoch FROM statement_timestamp()))::bigint AS seconds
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
        let pool = database(state)?;
        let connection = || async { crate::waits::DATABASE.checkout(pool).await.map_err(storage) };
        // No lock is held while this waits. Requests with units left do not
        // wait for each other or for a refill.
        let policies = policies(&mut *connection().await?, tenant, app).await?;
        let spend = || match self.cache.spend(tenant, &policies) {
            Spent::Yes => Some(Ok(())),
            Spent::Refused(wait) => Some(Err(Refusal::Limit(MINUTE, wait))),
            Spent::No => None,
        };
        if let Some(decision) = spend() {
            return decision;
        }
        let refill = self.cache.refill(tenant);
        let _turn = refill.lock().await;
        // The refill of another request can have decided this one.
        if let Some(decision) = spend() {
            return decision;
        }
        let mut db = connection().await?;
        let reserved = self.cache.reserve(tenant, app);
        // The function reads the policies again, after the wait. They can have
        // changed, or the minute has.
        let refills = munarium_store_pg::quota::refill(
            &mut db,
            tenant,
            app,
            reserved.held(""),
            reserved.held(app),
        )
        .await
        .map_err(refill_error)?;
        if let Some(refused) = refills.iter().find(|r| r.refused) {
            self.cache.exhaust(tenant, refused);
            return Err(Refusal::Limit(MINUTE, until_next(refused.seconds)));
        }
        reserved.spend(app, refills)?;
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
            crate::applications::check_live(state, a)
                .await
                .map_err(|e| Refusal::Failure(crate::rest::promote_auth_error(e)))?
        }
        _ => String::new(),
    };
    Ok((principal.tenant_id().to_string(), app))
}

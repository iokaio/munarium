// SPDX-License-Identifier: Apache-2.0
//! Deployment operators designate existing tenant management credentials.
//! Policy changes and their audit entries commit in the same transaction.
use crate::{
    config::{AuthMode, StaticRole},
    error::ApiError,
    middleware::Uid,
    replica_fleet::FleetIdentity,
    rest,
    state::{request_hash, AppState},
};
use axum::{
    extract::{Query, State},
    http::HeaderMap,
    Extension, Json,
};
use munarium_core::{sources::SourceStore, KernelError, Result};
use serde::{Deserialize, Serialize};
use sqlx::{PgConnection, PgPool};
use std::{
    collections::BTreeMap,
    sync::{Arc, OnceLock},
};
use utoipa::ToSchema;

pub(crate) mod bytes;
pub(crate) mod wire;
pub(crate) use minute::Refusal;
mod minute;
pub(crate) const DAY: &str = "ingested_bytes_per_day";
pub(crate) const STORED: &str = "stored_bytes";
pub(crate) use minute::principal;

pub(crate) fn counted(method: &str, route: &str) -> bool {
    (route.starts_with("/v1/") || route.starts_with("/v1.2/"))
        && !matches!(
            (method, route),
            ("POST", "/v1/application-tokens" | "/v1/application-grants")
                | ("PUT", "/v1/quotas")
                | ("GET" | "HEAD", "/v1/providers/{name}/health")
        )
}

/// Followed by the digest of the tenants that have an operator.
pub(crate) const CAPABILITY: &str = "quotas-v1/";
pub(crate) const MINUTE: &str = "requests_per_minute";

pub(crate) struct Quotas {
    /// Absent with the memory store, which has no quotas.
    pool: Option<PgPool>,
    sources: Arc<dyn SourceStore>,
    fleet: Arc<FleetIdentity>,
    cache: minute::Cache,
    operators: OnceLock<BTreeMap<String, String>>,
}

fn storage(error: sqlx::Error) -> KernelError {
    let code = error.as_database_error().and_then(|db| db.code());
    tracing::error!(sqlstate=?code,"quota storage failure");
    KernelError::Storage("quota storage unavailable".into())
}

fn forbidden() -> KernelError {
    KernelError::Forbidden("quota management is not permitted".into())
}
fn invalid() -> KernelError {
    KernelError::InvalidInput("invalid quota or revision".into())
}

impl Quotas {
    pub(crate) fn new(
        pool: Option<PgPool>,
        sources: Arc<dyn SourceStore>,
        fleet: Arc<FleetIdentity>,
    ) -> Self {
        Self {
            pool,
            sources,
            fleet,
            cache: Default::default(),
            operators: OnceLock::new(),
        }
    }

    fn database(&self) -> Result<&PgPool> {
        self.pool
            .as_ref()
            .ok_or_else(|| KernelError::InvalidInput("quotas require PostgreSQL".into()))
    }

    /// One operator token per enabled tenant. Keep only its fingerprint.
    pub(crate) fn configure(&self, auth: &AuthMode, selection: &str) -> Result<()> {
        let mut operators = BTreeMap::new();
        let problem = || {
            KernelError::InvalidInput("MUNARIUM_QUOTA_OPERATORS must identify one static management token per enabled tenant".into())
        };
        for hash in selection
            .split(',')
            .map(str::trim)
            .filter(|h| !h.is_empty())
        {
            let AuthMode::Static(tokens) = auth else {
                return Err(problem());
            };
            let mut found = tokens.iter().filter(|(token, _, _)| {
                !token.is_empty() && request_hash(token.as_bytes()) == hash
            });
            let Some((_, tenant, StaticRole::Mgmt)) = found.next() else {
                return Err(problem());
            };
            if tenant.is_empty()
                || found.next().is_some()
                || operators.insert(tenant.clone(), hash.to_owned()).is_some()
            {
                return Err(problem());
            }
        }
        self.operators.set(operators).map_err(|_| problem())
    }

    fn operator(&self, tenant: &str) -> Option<&String> {
        self.operators.get()?.get(tenant)
    }

    pub(crate) fn tenants(&self) -> Vec<String> {
        let operators = self.operators.get();
        operators
            .into_iter()
            .flatten()
            .map(|(t, _)| t.clone())
            .collect()
    }

    pub(crate) fn capability(&self) -> Option<String> {
        let operators = self.operators.get().filter(|m| !m.is_empty())?;
        let tenants = operators.keys().collect::<Vec<_>>();
        Some(format!(
            "{CAPABILITY}{}",
            request_hash(&serde_json::to_vec(&tenants).ok()?)
        ))
    }

    /// Whether requests and uploads are counted here. Without operators no
    /// tenant has a quota, so nothing is read, while the other replicas know of
    /// this one. After it lost contact a quota may have been set, and the
    /// database decides.
    pub(crate) fn counting(&self) -> bool {
        self.operators.get().is_some_and(|o| !o.is_empty()) || !self.fleet.in_contact()
    }

    /// Takes the lock of the environment until the change commits, so a replica
    /// that starts meanwhile reads the quota or is seen here.
    async fn compatible(&self, db: &mut PgConnection) -> Result<()> {
        let own = self.capability().ok_or_else(forbidden)?;
        let environment = self.fleet.environment();
        munarium_store_pg::fleet::lock_for_change(db, &environment).await?;
        let known = crate::replica_fleet::known_replicas(db, &environment).await?;
        match known.obstacle(&self.fleet.replica_id, &own) {
            None => Ok(()),
            Some(obstacle) => Err(KernelError::InvalidInput(format!(
                "a quota needs the same quota configuration on every running replica: {obstacle}"
            ))),
        }
    }

    pub(crate) async fn usage(&self, tenant: &str, app: Option<&str>, name: &str) -> Result<Usage> {
        if !matches!(name, MINUTE | DAY | STORED) {
            return Err(invalid());
        }
        if !self.counting() && app.is_none() {
            return Ok(empty(name));
        }
        let mut db = crate::waits::DATABASE
            .checkout(self.database()?)
            .await
            .map_err(storage)?;
        if let Some(app) = app {
            registered(&mut db, tenant, app).await?;
        }
        read(&mut db, tenant, app.unwrap_or_default(), name).await
    }
}

pub(crate) async fn startup(state: &AppState) -> Result<()> {
    let operators = std::env::var(crate::settings::QUOTA_OPERATORS.name).unwrap_or_default();
    initialize(state, &operators).await
}

pub(crate) async fn initialize(state: &AppState, operators: &str) -> Result<()> {
    state.quotas.configure(&state.config.auth, operators)?;
    if state.quotas.capability().is_some() {
        state.quotas.database()?;
    }
    crate::replica_fleet::join(state).await
}

#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct QuotaChange {
    pub application_id: Option<String>,
    /// requests_per_minute, ingested_bytes_per_day or stored_bytes.
    pub quota: String,
    /// The current revision, or zero for a new policy.
    pub revision: i64,
    pub value: Option<i64>,
    #[serde(default)]
    pub clear: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Subject {
    quota: Option<String>,
    application_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, ToSchema, sqlx::FromRow)]
pub(crate) struct Usage {
    /// requests_per_minute, ingested_bytes_per_day or stored_bytes.
    pub quota: String,
    pub value: Option<i64>,
    pub revision: i64,
    /// Grants issued in this UTC minute, or committed content bytes.
    pub used: i64,
}

use munarium_store_pg::quota::lock;

async fn registered(db: &mut PgConnection, tenant: &str, app: &str) -> Result<()> {
    let found:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM application_registrations WHERE tenant_id=$1 AND application_id=$2)")
        .bind(tenant).bind(app).fetch_one(db).await.map_err(storage)?;
    if !found {
        return Err(forbidden());
    }
    Ok(())
}

fn empty(name: &str) -> Usage {
    Usage {
        quota: name.into(),
        value: None,
        revision: 0,
        used: 0,
    }
}

async fn read(db: &mut PgConnection, tenant: &str, app: &str, name: &str) -> Result<Usage> {
    let row=sqlx::query_as::<_,Usage>("SELECT p.quota,p.ceiling AS value,p.revision,
        CASE WHEN p.quota=$4 THEN
            CASE WHEN p.window_id=floor(extract(epoch FROM statement_timestamp())/60)::bigint THEN p.issued ELSE 0 END
            ELSE COALESCE(b.used,0) END AS used
        FROM quota_policies p LEFT JOIN quota_bytes b ON b.tenant_id=p.tenant_id AND b.application_id=p.application_id
            AND b.bucket=CASE WHEN p.quota=$5 THEN -1 ELSE floor(extract(epoch FROM statement_timestamp())/86400)::bigint END
        WHERE p.tenant_id=$1 AND p.application_id=$2 AND p.quota=$3")
        .bind(tenant).bind(app).bind(name).bind(MINUTE).bind(STORED).fetch_optional(db).await.map_err(storage)?;
    Ok(row.unwrap_or_else(|| empty(name)))
}

#[utoipa::path(get,path="/v1/quotas",tag="settings",
    params(("quota"=Option<String>,Query,description="requests_per_minute (default), ingested_bytes_per_day or stored_bytes."),("application_id"=Option<String>,Query,description="Registered application in the caller's tenant")),
    responses((status=200,body=Usage),(status=403,description="Management credential required")))]
pub(crate) async fn get_quotas(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(subject): Query<Subject>,
) -> std::result::Result<Json<Usage>, ApiError> {
    let ctx = rest::auth_ctx(&state, &headers)?;
    ctx.require_mgmt()?;
    if ctx.disabled_mode {
        return Err(forbidden().into());
    }
    Ok(Json(
        state
            .quotas
            .usage(
                &ctx.tenant_id,
                subject.application_id.as_deref(),
                subject.quota.as_deref().unwrap_or(MINUTE),
            )
            .await?,
    ))
}

#[utoipa::path(put,path="/v1/quotas",tag="settings",request_body=QuotaChange,
    responses((status=200,body=Usage),(status=403,description="Quota authority required"),
        (status=400,description="Invalid value, stale revision or incompatible fleet")))]
pub(crate) async fn set_quota(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    uid: Option<Extension<Uid>>,
    Json(change): Json<QuotaChange>,
) -> std::result::Result<Json<Usage>, ApiError> {
    let ctx = rest::auth_ctx(&state, &headers)?;
    ctx.require_mgmt()?;
    let tenant = &ctx.tenant_id;
    let fingerprint = state.quotas.operator(tenant).ok_or_else(forbidden)?;
    let operator = rest::bearer(&headers)
        .is_some_and(|b| crate::state::constant_time_eq(fingerprint, &request_hash(b.as_bytes())));
    if ctx.disabled_mode || (!operator && (change.application_id.is_none() || change.clear)) {
        return Err(forbidden().into());
    }
    let name = change.quota.as_str();
    if !matches!(name, MINUTE | DAY | STORED)
        || change.value.is_some() == change.clear
        || change.value.is_some_and(|v| v < 0)
        || change.application_id.as_deref() == Some("")
    {
        return Err(invalid().into());
    }
    let app = change.application_id.as_deref().unwrap_or_default();
    if name != MINUTE && change.value.is_some() {
        state.quotas.recover(tenant).await?;
    }
    let mut tx = state.quotas.database()?.begin().await.map_err(storage)?;
    lock(&mut tx, tenant).await?;
    if !app.is_empty() {
        registered(&mut tx, tenant, app).await?;
        if let Some(parent) = read(&mut tx, tenant, "", name).await?.value {
            if change.value.is_some_and(|v| v > parent) {
                return Err(forbidden().into());
            }
        }
    }
    let before = read(&mut tx, tenant, app, name).await?;
    if !operator
        && before
            .value
            .is_some_and(|old| change.value.is_none_or(|v| v > old))
    {
        return Err(forbidden().into());
    }
    if before.revision != change.revision {
        return Err(invalid().into());
    }
    if change.value.is_some() {
        state.quotas.compatible(&mut tx).await?;
        if name != MINUTE {
            tokio::time::timeout(
                std::time::Duration::from_secs(5),
                state.quotas.baseline(&mut tx, tenant),
            )
            .await
            .map_err(|_| KernelError::Storage("quota baseline timed out".into()))??;
        }
    }
    let revision = change.revision.checked_add(1).ok_or_else(invalid)?;
    sqlx::query(
        "INSERT INTO quota_policies (tenant_id,application_id,quota,revision,ceiling)
        VALUES ($1,$2,$3,$4,$5) ON CONFLICT (tenant_id,application_id,quota)
        DO UPDATE SET revision=excluded.revision,ceiling=excluded.ceiling",
    )
    .bind(tenant)
    .bind(app)
    .bind(name)
    .bind(revision)
    .bind(change.value)
    .execute(&mut *tx)
    .await
    .map_err(storage)?;
    sqlx::query("INSERT INTO quota_changes(tenant_id,application_id,quota,revision,actor,operator_change,previous_ceiling,ceiling)
        VALUES($1,$2,$3,$4,$5,$6,$7,$8)")
        .bind(tenant).bind(app).bind(name).bind(revision).bind(crate::middleware::uid_or_anonymous(uid.as_ref()))
        .bind(operator).bind(before.value).bind(change.value).execute(&mut *tx).await.map_err(storage)?;
    let result = read(&mut tx, tenant, app, name).await?;
    tx.commit().await.map_err(storage)?;
    Ok(Json(result))
}

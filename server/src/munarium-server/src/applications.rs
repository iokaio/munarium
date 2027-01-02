// SPDX-License-Identifier: Apache-2.0
//! Tenant application credentials. Each operation commits its public receipt
//! with the change. The returned credential exists only in the first response.
mod grant;
mod policy;
mod rights;
mod workload;
pub(crate) use policy::Policies;
pub use workload::WorkloadBinding;
pub mod management;

pub(crate) fn is_application_token(jti: &str) -> bool {
    jti.starts_with("app-") || jti.starts_with("grant-")
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum GrantKind {
    User,
    Service,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct GrantRequest {
    purpose: String,
    rule_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    identity_token: Option<String>,
}

use crate::{
    error::ApiError,
    interactions::InteractionMeta,
    rest,
    state::{request_hash, AppState, TOKEN_EXPIRED_DETAIL, TOKEN_REVOKED_DETAIL},
};
use axum::{
    extract::State,
    http::HeaderMap,
    response::{IntoResponse, Response},
    Json,
};
use munarium_core::{KernelError, Result};
use munarium_store_pg::applications as store;
use rights::Rights;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::PgConnection;
use std::sync::Arc;
use utoipa::ToSchema;

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct Registration {
    /// When present, this key can only issue the specified kind of read grant.
    #[serde(skip_serializing_if = "Option::is_none")]
    grant_kind: Option<GrantKind>,
    name: String,
    owner: String,
    scopes: Vec<String>,
    access_level: i32,
    compartments: Vec<String>,
    runbooks: Vec<String>,
    max_ttl_secs: u64,
    /// Unix seconds. Set this to the review deadline when review is required.
    expires_at: i64,
}
impl Registration {
    fn rights(&self) -> Rights<'_> {
        Rights {
            scopes: &self.scopes,
            level: self.access_level,
            compartments: &self.compartments,
            runbooks: &self.runbooks,
            seconds: self.max_ttl_secs,
        }
    }
    // Check the current scope policy even for registrations stored before
    // a scope became restricted to named people.
    fn permits(&self, requested: &Rights<'_>) -> bool {
        !munarium_access::requires_named_person(requested.scopes)
            && self.rights().permits(requested)
    }
    fn validate(&self) -> Result<()> {
        if !text(&self.name)
            || !text(&self.owner)
            || self.access_level < 0
            || self.scopes.is_empty()
            || (self.grant_kind.is_some()
                && (!policy::read_scopes(&self.scopes) || self.max_ttl_secs > 900))
            || munarium_access::requires_named_person(&self.scopes)
            || !self
                .scopes
                .iter()
                .all(|s| munarium_access::KNOWN_SCOPES.contains(&s.as_str()))
            || !self
                .compartments
                .iter()
                .chain(&self.runbooks)
                .all(|s| text(s))
            || !(1..=munarium_access::MAX_TTL_SECS).contains(&self.max_ttl_secs)
            || self.expires_at <= chrono::Utc::now().timestamp()
            || chrono::DateTime::from_timestamp(self.expires_at, 0).is_none()
        {
            return Err(invalid());
        }
        Ok(())
    }
}
fn text(s: &str) -> bool {
    !s.is_empty() && s.len() <= 256 && s.trim() == s && !s.chars().any(char::is_control)
}
fn invalid() -> KernelError {
    KernelError::InvalidInput("invalid application credential request".into())
}
// Driver messages may contain values, identifiers and connection details.
// Only static operation names, SQLSTATE and fixed error classes are safe here.
fn storage(operation: &'static str) -> impl FnOnce(sqlx::Error) -> KernelError {
    move |error| {
        use sqlx::Error;
        if let Some(code) = error.as_database_error().and_then(|db| db.code()) {
            tracing::error!(operation, sqlstate = %code, "application credential storage failure");
        } else {
            let class = match error {
                Error::Configuration(_) => "configuration",
                Error::InvalidArgument(_) => "invalid_argument",
                Error::Database(_) => "database",
                Error::Io(_) => "io",
                Error::Tls(_) => "tls",
                Error::Protocol(_) => "protocol",
                Error::RowNotFound => "row_not_found",
                Error::TypeNotFound { .. } => "type_not_found",
                Error::ColumnIndexOutOfBounds { .. } | Error::ColumnNotFound(_) => "column",
                Error::ColumnDecode { .. } | Error::Decode(_) => "decode",
                Error::Encode(_) => "encode",
                Error::PoolTimedOut => "pool_timeout",
                Error::PoolClosed => "pool_closed",
                Error::WorkerCrashed => "worker_crashed",
                Error::BeginFailed => "begin_failed",
                _ => "other",
            };
            tracing::error!(operation, class, "application credential storage failure");
        }
        KernelError::Storage("application credential store unavailable".into())
    }
}
fn missing() -> KernelError {
    KernelError::NotFound {
        kind: "application credential",
        id: "unknown".into(),
    }
}
fn refused() -> KernelError {
    KernelError::Unauthenticated("invalid application credential".into())
}
fn expired() -> KernelError {
    KernelError::Unauthenticated(TOKEN_EXPIRED_DETAIL.into())
}
fn suspended() -> KernelError {
    KernelError::Unauthenticated(crate::state::APPLICATION_SUSPENDED_DETAIL.into())
}
fn revoked() -> KernelError {
    KernelError::Unauthenticated(TOKEN_REVOKED_DETAIL.into())
}
fn pool(state: &AppState) -> Result<&sqlx::PgPool> {
    state
        .pg_pool()
        .ok_or_else(|| KernelError::Storage("application credentials require PostgreSQL".into()))
}
fn id(prefix: &str) -> String {
    format!("{prefix}-{}", uuid::Uuid::new_v4().simple())
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum ApplicationCommand {
    Register {
        operation_id: String,
        registration: Registration,
    },
    Describe {
        application_id: String,
    },
    Replace {
        operation_id: String,
        application_id: String,
        revision: i64,
        registration: Registration,
    },
    SetState {
        operation_id: String,
        application_id: String,
        revision: i64,
        state: String,
    },
    RevokeKey {
        operation_id: String,
        application_id: String,
        key_id: String,
    },
    RevokeToken {
        operation_id: String,
        application_id: String,
        jti: String,
    },
    IssueKey {
        operation_id: String,
        application_id: String,
        expires_at: i64,
    },
    /// Let one cloud workload act as this application without a key. Binding
    /// the same workload again replaces its earlier binding.
    BindWorkload {
        operation_id: String,
        application_id: String,
        workload: WorkloadBinding,
    },
    UnbindWorkload {
        operation_id: String,
        application_id: String,
        workload_id: String,
    },
}

impl ApplicationCommand {
    pub(crate) fn approval_action(&self) -> Option<&'static str> {
        Some(match self {
            Self::Describe { .. } => return None,
            Self::Register { .. } => "application.register",
            Self::Replace { .. } => "application.replace",
            Self::SetState { .. } => "application.set-state",
            Self::IssueKey { .. } | Self::BindWorkload { .. } => "application.issue-key",
            Self::RevokeKey { .. } | Self::UnbindWorkload { .. } => "application.revoke-key",
            Self::RevokeToken { .. } => "token.revoke",
        })
    }
}

#[derive(Clone)]
pub(crate) struct Issuance {
    pub tenant: String,
    pub uid: String,
    pub jti: String,
    pub owner: crate::interactions::Owner,
}

fn response(value: Value) -> Response {
    let mut response = Json(value).into_response();
    response.headers_mut().insert(
        axum::http::header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("no-store"),
    );
    response.extensions_mut().insert(InteractionMeta {
        redact_response: true,
        ..Default::default()
    });
    response
}

#[derive(Clone, Copy)]
struct Operation<'a>(store::Operation<'a>);
impl<'a> Operation<'a> {
    fn new(tenant: &'a str, actor: &'a str, id: &'a str) -> Self {
        Self(store::Operation { tenant, actor, id })
    }

    // The unique row serializes even two simultaneous first attempts. An
    // uncommitted placeholder disappears if the operation fails.
    async fn begin(
        &self,
        db: &mut PgConnection,
        request: &impl Serialize,
    ) -> Result<Option<Value>> {
        if !text(self.0.id) {
            return Err(invalid());
        }
        let fingerprint = request_hash(&serde_json::to_vec(request).map_err(|_| invalid())?);
        if self
            .0
            .reserve(&mut *db, &fingerprint)
            .await
            .map_err(storage("reserve_operation"))?
        {
            return Ok(None);
        }
        self.replay(db, &fingerprint).await
    }

    async fn replay(&self, db: &mut PgConnection, fingerprint: &str) -> Result<Option<Value>> {
        let row = self.0.earlier(db).await.map_err(storage("read_receipt"))?;
        let Some((prior, receipt)) = row else {
            return Ok(None);
        };
        if fingerprint != prior {
            return Err(KernelError::IdempotencyMismatch);
        }
        Ok(Some(receipt))
    }
    async fn finish(&self, db: &mut PgConnection, receipt: &Value) -> Result<()> {
        self.0
            .finish(db, receipt)
            .await
            .map_err(storage("save_receipt"))
    }
    async fn audit_grant(
        &self,
        db: &mut PgConnection,
        revision: i64,
        event: &str,
        receipt: &Value,
        request_id: &str,
    ) -> Result<()> {
        let entry = entry(revision, event, receipt, receipt["key_id"].as_str());
        self.0
            .audit_grant(db, &entry, request_id)
            .await
            .map_err(storage("audit_grant"))
    }

    async fn audit(
        &self,
        db: &mut PgConnection,
        app: &str,
        revision: i64,
        event: &str,
        receipt: &Value,
    ) -> Result<()> {
        let key = receipt["key_id"]
            .as_str()
            .or(receipt["workload_id"].as_str());
        self.0
            .audit(db, app, &entry(revision, event, receipt, key))
            .await
            .map_err(storage("audit_operation"))
    }
}

fn entry<'a>(
    revision: i64,
    event: &'a str,
    receipt: &'a Value,
    key_id: Option<&'a str>,
) -> store::Entry<'a> {
    store::Entry {
        revision,
        event,
        key_id,
        jti: receipt["jti"].as_str(),
        signing_id: receipt["signing_id"].as_str(),
    }
}

#[utoipa::path(post,path="/v1/applications",tag="access-tokens",request_body=ApplicationCommand,
    responses((status=200,description="Public receipt. A newly issued key appears once.",body=Object),
    (status=403,description="Static management credential required"),(status=422,description="Operation ID reused with other inputs")))]
pub async fn manage_application(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    uid: Option<axum::Extension<crate::middleware::Uid>>,
    input: std::result::Result<Json<ApplicationCommand>, axum::extract::rejection::JsonRejection>,
) -> std::result::Result<Response, ApiError> {
    let Json(command) = input.map_err(|_| invalid())?;
    let ctx = rest::auth_ctx(&state, &headers)?;
    if let Some(key) = command.approval_action() {
        crate::dashboard::approvals::guard(&state, key)?;
    }
    ctx.require_mgmt()?;
    if ctx.disabled_mode {
        return Err(refused().into());
    }
    let actor = format!(
        "management/{}",
        crate::middleware::uid_or_anonymous(uid.as_ref())
    );
    let tenant = &ctx.tenant_id;
    let mut tx = pool(&state)?
        .begin()
        .await
        .map_err(storage("begin_management"))?;
    let receipt = manage_in(&mut tx, tenant, &actor, command).await?;
    tx.commit().await.map_err(storage("commit_management"))?;
    Ok(response(receipt))
}

pub(crate) async fn manage_in(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    tenant: &str,
    actor: &str,
    command: ApplicationCommand,
) -> std::result::Result<Value, ApiError> {
    let (operation_id, application_id) = match &command {
        ApplicationCommand::Register { operation_id, .. } => (operation_id, id("application")),
        ApplicationCommand::IssueKey {
            operation_id,
            application_id,
            ..
        }
        | ApplicationCommand::Replace {
            operation_id,
            application_id,
            ..
        }
        | ApplicationCommand::SetState {
            operation_id,
            application_id,
            ..
        }
        | ApplicationCommand::RevokeKey {
            operation_id,
            application_id,
            ..
        }
        | ApplicationCommand::RevokeToken {
            operation_id,
            application_id,
            ..
        }
        | ApplicationCommand::BindWorkload {
            operation_id,
            application_id,
            ..
        }
        | ApplicationCommand::UnbindWorkload {
            operation_id,
            application_id,
            ..
        } => (operation_id, application_id.clone()),
        ApplicationCommand::Describe { application_id } => {
            let row = lock_registration(tx, tenant, application_id).await?;
            let keys = store::keys(&mut **tx, tenant, application_id)
                .await
                .map_err(storage("list_keys"))?;
            let workloads =
                munarium_store_pg::application_workloads::list(&mut **tx, tenant, application_id)
                    .await
                    .map_err(storage("list_workloads"))?;
            return Ok(
                json!({"application_id":application_id,"revision":row.revision,"state":row.state,"registration":row.registration.0,"keys":keys,"workloads":workloads}),
            );
        }
    };
    let app = application_id.as_str();
    let op = Operation::new(tenant, actor, operation_id);
    if let Some(receipt) = op.begin(tx, &command).await? {
        return Ok(receipt);
    }
    let mut receipt = json!({"application_id":app,"operation_id":operation_id});
    let mut secret = None;
    let (revision, event) = if let ApplicationCommand::Register { registration, .. } = &command {
        registration.validate()?;
        store::register(
            &mut **tx,
            tenant,
            app,
            actor,
            registration,
            registration.expires_at,
        )
        .await
        .map_err(storage("register_application"))?;
        receipt["state"] = json!("active");
        (1, "registered")
    } else {
        let row = lock_registration(tx, tenant, app).await?;
        match &command {
            ApplicationCommand::IssueKey { expires_at, .. } => {
                row.active().map_err(rest::promote_auth_error)?;
                if *expires_at <= chrono::Utc::now().timestamp()
                    || *expires_at > row.registration.expires_at
                {
                    return Err(invalid().into());
                }
                let count = store::active_keys(&mut **tx, tenant, app)
                    .await
                    .map_err(storage("count_active_keys"))?;
                if count >= 2 {
                    return Err(KernelError::InvalidInput(
                        "two application keys are already active".into(),
                    )
                    .into());
                }
                let key_id = id("key");
                let key = format!(
                    "{key_id}.{}{}",
                    uuid::Uuid::new_v4().simple(),
                    uuid::Uuid::new_v4().simple()
                );
                let digest = request_hash(key.as_bytes());
                store::add_key(&mut **tx, tenant, app, &key_id, &digest, *expires_at)
                    .await
                    .map_err(storage("issue_key"))?;
                secret = Some(key);
                receipt["key_id"] = json!(key_id);
                receipt["expires_at"] = json!(expires_at);
                (row.revision, "key_issued")
            }
            ApplicationCommand::RevokeKey { key_id, .. } => {
                if !store::revoke_key(&mut **tx, tenant, app, key_id)
                    .await
                    .map_err(storage("revoke_key"))?
                {
                    return Err(missing().into());
                }
                receipt["key_id"] = json!(key_id);
                (row.revision, "key_revoked")
            }
            ApplicationCommand::BindWorkload { workload, .. } => {
                row.active().map_err(rest::promote_auth_error)?;
                let (workload_id, replaced) =
                    workload.bind(tx, tenant, app, &row.registration).await?;
                receipt["workload_id"] = json!(workload_id);
                receipt["expires_at"] = json!(workload.expires_at());
                if let Some(replaced) = replaced {
                    receipt["replaced"] = json!(replaced);
                }
                (row.revision, "workload_bound")
            }
            ApplicationCommand::UnbindWorkload { workload_id, .. } => {
                if !munarium_store_pg::application_workloads::unbind(
                    &mut **tx,
                    tenant,
                    Some(app),
                    workload_id,
                )
                .await
                .map_err(storage("unbind_workload"))?
                {
                    return Err(missing().into());
                }
                receipt["workload_id"] = json!(workload_id);
                (row.revision, "workload_unbound")
            }
            ApplicationCommand::RevokeToken { jti, .. } => {
                let (key_id, signing_id, issued_at_revision) =
                    store::revoke_token(&mut **tx, tenant, app, jti)
                        .await
                        .map_err(storage("revoke_token"))?
                        .ok_or_else(missing)?;
                receipt["key_id"] = json!(key_id);
                receipt["signing_id"] = json!(signing_id);
                receipt["jti"] = json!(jti);
                (issued_at_revision, "token_revoked")
            }
            ApplicationCommand::Replace {
                registration,
                revision,
                ..
            } => {
                row.can_change(*revision)?;
                registration.validate()?;
                if registration.grant_kind != row.registration.grant_kind {
                    return Err(invalid().into());
                }
                store::replace(
                    &mut **tx,
                    tenant,
                    app,
                    registration,
                    registration.expires_at,
                )
                .await
                .map_err(storage("replace_registration"))?;
                (row.revision + 1, "updated")
            }
            ApplicationCommand::SetState {
                state, revision, ..
            } => {
                row.can_change(*revision)?;
                if !matches!(state.as_str(), "active" | "suspended" | "revoked") {
                    return Err(invalid().into());
                }
                store::set_state(&mut **tx, tenant, app, state)
                    .await
                    .map_err(storage("change_application_state"))?;
                receipt["state"] = json!(state);
                (row.revision + 1, state.as_str())
            }
            _ => return Err(invalid().into()),
        }
    };
    receipt["revision"] = json!(revision);
    receipt["event"] = json!(event);
    op.audit(tx, app, revision, event, &receipt).await?;
    op.finish(tx, &receipt).await?;
    if let Some(key) = secret {
        receipt["key"] = json!(key)
    }
    Ok(receipt)
}

/// The registration as the present transaction holds it.
struct Current(store::Current<Registration>);
impl std::ops::Deref for Current {
    type Target = store::Current<Registration>;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}
impl Current {
    fn active(&self) -> Result<()> {
        active(false, false, &self.state, self.expired)
    }
    fn can_change(&self, expected: i64) -> Result<()> {
        if self.state == "revoked" || self.revision != expected {
            return Err(invalid());
        }
        Ok(())
    }
}
async fn lock_registration(db: &mut PgConnection, tenant: &str, app: &str) -> Result<Current> {
    store::lock(db, tenant, app)
        .await
        .map_err(storage("lock_registration"))?
        .map(Current)
        .ok_or_else(missing)
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ApplicationExchange {
    #[serde(skip_serializing_if = "Option::is_none")]
    grant: Option<GrantRequest>,
    operation_id: String,
    tenant: String,
    application_id: String,
    scopes: Vec<String>,
    access_level: i32,
    compartments: Vec<String>,
    runbooks: Vec<String>,
    ttl_secs: u64,
}

// Bound refusal history by application and reason, independently of the
// operation ID and sampled key handle. Replicas use the database clock.
async fn count_key_refusal<'e>(
    db: impl sqlx::Executor<'e, Database = sqlx::Postgres>,
    tenant: &str,
    app: &str,
    revision: i64,
    event: &str,
    sample: Option<&str>,
) -> Result<()> {
    let actor = match event {
        "exchange_refused_unknown" | "exchange_refused_invalid" => "unknown",
        _ => sample.unwrap_or("unknown"),
    };
    let refused = store::RefusedExchange {
        revision,
        event,
        sample,
        actor,
    };
    store::count_exchange_refusal(db, tenant, app, &refused)
        .await
        .map_err(storage("count_exchange_refusal"))
}

enum Credential<'a> {
    /// The digest of an application key.
    Key(String),
    Workload(workload::Proof<'a>),
}

fn refusal_event(error: &KernelError) -> &'static str {
    match error {
        KernelError::Unauthenticated(reason) if reason == TOKEN_EXPIRED_DETAIL => {
            "exchange_refused_expired"
        }
        KernelError::Unauthenticated(reason)
            if reason == crate::state::APPLICATION_SUSPENDED_DETAIL =>
        {
            "exchange_refused_suspended"
        }
        _ => "exchange_refused_revoked",
    }
}

// A plain read comes first, including for receipt and revocation requests.
// No transaction or database connection is held across an issuer request.
struct VerifiedKey<'a> {
    tenant: &'a str,
    app: &'a str,
    /// The public ID of the key or of the workload binding.
    key_id: std::borrow::Cow<'a, str>,
    credential: Credential<'a>,
    mode: Option<String>,
    revision: i64,
}

impl<'a> VerifiedKey<'a> {
    async fn read(
        state: &'a AppState,
        headers: &'a HeaderMap,
        tenant: &'a str,
        app: &'a str,
    ) -> std::result::Result<Self, ApiError> {
        if matches!(state.config.auth, crate::config::AuthMode::Disabled) {
            return Err(refused().into());
        }
        let key = rest::bearer(headers).ok_or_else(refused)?;
        if let Some(workload) = workload::read(state, key, tenant, app).await? {
            return Ok(workload);
        }
        let (key_id, _) = key.split_once('.').ok_or_else(refused)?;
        let db = pool(state)?;
        let row = store::presented_key(db, tenant, app, key_id)
            .await
            .map_err(storage("read_application_key"))?
            .ok_or_else(refused)?;
        let digest = request_hash(key.as_bytes());
        let revision = row.revision;
        if !row
            .digest
            .as_deref()
            .is_some_and(|hash| crate::state::constant_time_eq(hash, &digest))
        {
            let event = if row.digest.is_some() {
                "exchange_refused_invalid"
            } else {
                "exchange_refused_unknown"
            };
            let sample = key_id
                .strip_prefix("key-")
                .filter(|s| s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit()))
                .map(|_| key_id);
            count_key_refusal(db, tenant, app, revision, event, sample).await?;
            return Err(refused().into());
        }
        let checked = Self {
            tenant,
            app,
            key_id: key_id.into(),
            credential: Credential::Key(digest),
            mode: row.mode,
            revision,
        };
        if let Err(e) = active(
            row.key_revoked,
            row.key_expired.unwrap_or(true),
            &row.state,
            row.expired,
        ) {
            checked.count(db, revision, &e).await?;
            return Err(rest::promote_auth_error(e));
        }
        Ok(checked)
    }

    async fn count<'e>(
        &self,
        db: impl sqlx::Executor<'e, Database = sqlx::Postgres>,
        revision: i64,
        error: &KernelError,
    ) -> Result<()> {
        count_key_refusal(
            db,
            self.tenant,
            self.app,
            revision,
            refusal_event(error),
            Some(&self.key_id),
        )
        .await
    }

    // New grants have passed proof verification. Receipts and management
    // need only the proved key. Charge once before locking the registration.
    async fn admit_and_lock(
        &self,
        state: &AppState,
    ) -> std::result::Result<
        (sqlx::Transaction<'static, sqlx::Postgres>, Current),
        crate::quotas::Refusal,
    > {
        state.quotas.charge(self.tenant, self.app).await?;
        let db = pool(state)?;
        let mut tx = db.begin().await.map_err(storage("begin_exchange"))?;
        let row = match lock_registration(&mut tx, self.tenant, self.app).await {
            Err(KernelError::NotFound { .. }) => return Err(refused().into()),
            other => other?,
        };
        let (is_revoked, is_expired) = match &self.credential {
            Credential::Key(digest) => {
                let (current_digest, is_revoked, is_expired) =
                    store::key(&mut *tx, self.tenant, self.app, &self.key_id)
                        .await
                        .map_err(storage("recheck_application_key"))?
                        .ok_or_else(refused)?;
                if !crate::state::constant_time_eq(&current_digest, digest) {
                    return Err(refused().into());
                }
                (is_revoked, is_expired)
            }
            Credential::Workload(proof) => proof
                .recheck(&mut tx, self.tenant, &self.key_id)
                .await
                .map_err(crate::quotas::Refusal::Failure)?,
        };
        if let Err(error) = active(is_revoked, is_expired, &row.state, row.expired) {
            self.count(&mut *tx, row.revision, &error).await?;
            tx.commit().await.map_err(storage("commit_key_refusal"))?;
            return Err(crate::quotas::Refusal::Failure(rest::promote_auth_error(
                error,
            )));
        }
        Ok((tx, row))
    }
}

fn active(
    key_revoked: bool,
    key_expired: bool,
    state: &str,
    registration_expired: bool,
) -> Result<()> {
    if key_revoked {
        return Err(revoked());
    }
    if key_expired {
        return Err(expired());
    }
    if state == "suspended" {
        return Err(suspended());
    }
    if state != "active" {
        return Err(revoked());
    }
    if registration_expired {
        return Err(expired());
    }
    Ok(())
}

#[utoipa::path(post,path="/v1/application-tokens",tag="access-tokens",request_body=ApplicationExchange,
    responses((status=200,description="Token receipt. The first response includes the bearer.",body=Object),
    (status=401,description="Credential or identity proof refused, expired, revoked or already used"),
    (status=403,description="Request exceeds the registration or current grant authority"),
    (status=503,description="Issuer keys unavailable"),
    (status=422,description="Operation ID reused with other inputs")))]
pub async fn exchange_application_key(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    axum::Extension(request_id): axum::Extension<crate::middleware::RequestId>,
    input: std::result::Result<Json<ApplicationExchange>, axum::extract::rejection::JsonRejection>,
) -> std::result::Result<Response, ApiError> {
    let Json(req) = input.map_err(|_| invalid())?;
    let tenant = &req.tenant;
    let app = &req.application_id;
    let key = VerifiedKey::read(&state, &headers, tenant, app).await?;
    let db = pool(&state)?;
    let key_id = &*key.key_id;
    let actor = if req.grant.is_some() { app } else { key_id };
    let op = Operation::new(tenant, actor, &req.operation_id);
    if !text(&req.operation_id) {
        return Err(invalid().into());
    }
    let fingerprint = request_hash(&serde_json::to_vec(&req).map_err(|_| invalid())?);
    // An earlier receipt can be recovered even when the issuer is offline.
    // Only a locked recheck of the key can release the public response.
    let grant = if let Some(request) = &req.grant {
        let prior =
            op.0.exists(db)
                .await
                .map_err(storage("find_grant_receipt"))?;
        if prior {
            let (mut tx, _) = match key.admit_and_lock(&state).await {
                Ok(locked) => locked,
                Err(refusal) => return Ok(refusal.into_response()),
            };
            return Ok(response(
                op.replay(&mut tx, &fingerprint)
                    .await?
                    .ok_or_else(refused)?,
            ));
        }
        match grant::Grant::prepare(&state, &key, request).await {
            Ok(g) => Some(g),
            Err(error) => {
                count_key_refusal(
                    db,
                    tenant,
                    app,
                    key.revision,
                    "grant_refused_proof",
                    Some(key_id),
                )
                .await?;
                return Err(error);
            }
        }
    } else {
        None
    };
    let (mut tx, row) = match key.admit_and_lock(&state).await {
        Ok(locked) => locked,
        Err(refusal) => return Ok(refusal.into_response()),
    };
    let mut receipt = json!({"application_id":app,"revision":row.revision,"operation_id":req.operation_id,"key_id":key_id});
    if let Some(prior) = op.replay(&mut tx, &fingerprint).await? {
        return Ok(response(prior));
    }
    let rights = Rights {
        scopes: &req.scopes,
        level: req.access_level,
        compartments: &req.compartments,
        runbooks: &req.runbooks,
        seconds: req.ttl_secs,
    };
    let issue_time = match &grant {
        Some(g) => match g.confirm(&mut tx, &key, &row, &rights).await {
            Ok(now) => now,
            Err(error) => {
                count_key_refusal(
                    &mut *tx,
                    tenant,
                    app,
                    row.revision,
                    "grant_refused_authority",
                    Some(key_id),
                )
                .await?;
                tx.commit().await.map_err(storage("commit_grant_refusal"))?;
                return Err(error);
            }
        },
        None => chrono::Utc::now().timestamp(),
    };
    if row.registration.grant_kind.is_some() != grant.is_some()
        || !row.registration.permits(&rights)
        || issue_time + req.ttl_secs as i64 > row.registration.expires_at
    {
        op.audit(
            &mut tx,
            app,
            row.revision,
            "exchange_refused_rights",
            &receipt,
        )
        .await?;
        tx.commit()
            .await
            .map_err(storage("commit_rights_refusal"))?;
        return Err(
            KernelError::Forbidden("request exceeds the application registration".into()).into(),
        );
    }
    // A user grant uses up the identity token of the user. In the other two
    // cases the workload token is the only proof and is used up here.
    if let Credential::Workload(proof) = &key.credential {
        let user_proof = grant.as_ref().is_some_and(|g| g.proof.is_some());
        if !user_proof && !proof.consume(&mut tx, tenant, key_id).await? {
            count_key_refusal(
                &mut *tx,
                tenant,
                app,
                row.revision,
                "workload_refused_reuse",
                Some(key_id),
            )
            .await?;
            tx.commit().await.map_err(storage("commit_proof_reuse"))?;
            return Err(KernelError::Unauthenticated("identity proof already used".into()).into());
        }
    }
    let keys = state.tokens.keys();
    let signing_id = keys.signing_id().ok_or_else(|| {
        KernelError::InvalidInput("application exchange requires an Ed25519 signing key".into())
    })?;
    let mut claims = munarium_access::prepare_claims(
        grant.as_ref().map_or(app.as_str(), |g| g.uid.as_str()),
        tenant,
        req.access_level,
        req.compartments,
        req.scopes,
        Some(req.runbooks),
        None,
        req.ttl_secs,
        id(if grant.is_some() { "grant" } else { "app" }),
    )
    .map_err(|_| invalid())?;
    // Use the same instant as the absolute-deadline check.
    claims.iat = issue_time;
    claims.exp = issue_time + req.ttl_secs as i64;
    let token = keys.sign(&claims).map_err(|_| invalid())?;
    let g = grant.as_ref();
    let issued = store::NewToken {
        jti: &claims.jti,
        uid: &claims.sub,
        access_level: claims.lvl,
        compartments: &claims.cmp,
        scopes: &claims.scopes,
        runbooks: claims.rb.as_deref(),
        key_id,
        expires_at: claims.exp,
        revision: row.revision,
        signing_id,
        seconds: claims.exp - claims.iat,
        grant: g.map(|g| store::NewGrant {
            kind: g.kind,
            subject: &g.subject,
            issuer: g.issuer.as_deref(),
            owner: g.owner,
            purpose: &g.rule.purpose,
            rule: &g.rule.id,
            policy_revision: g.policy.revision,
            proof_digest: g.proof.as_deref(),
        }),
    };
    if !store::issue(&mut *tx, tenant, app, &issued)
        .await
        .map_err(storage("issue_application_token"))?
    {
        count_key_refusal(
            &mut *tx,
            tenant,
            app,
            row.revision,
            "grant_refused_reuse",
            Some(key_id),
        )
        .await?;
        tx.commit().await.map_err(storage("commit_proof_reuse"))?;
        return Err(KernelError::Unauthenticated("identity proof already used".into()).into());
    }
    match &key.credential {
        Credential::Key(_) => store::record_key_use(&mut *tx, tenant, app, key_id).await,
        Credential::Workload(_) => {
            munarium_store_pg::application_workloads::record_use(&mut *tx, tenant, key_id).await
        }
    }
    .map_err(storage("record_key_use"))?;
    receipt["jti"] = json!(claims.jti);
    receipt["signing_id"] = json!(signing_id);
    receipt["expires_at"] = json!(claims.exp);
    if let Some(g) = grant {
        receipt["kind"] = json!(g.kind);
        receipt["subject"] = json!(g.subject);
        receipt["uid"] = json!(g.uid);
        receipt["purpose"] = json!(g.rule.purpose);
        receipt["policy_revision"] = json!(g.policy.revision);
        op.audit_grant(
            &mut tx,
            row.revision,
            "grant_issued",
            &receipt,
            &request_id.0,
        )
        .await?;
    } else {
        op.audit(&mut tx, app, row.revision, "token_issued", &receipt)
            .await?;
    }
    op.0.record(&mut *tx, &fingerprint, &receipt)
        .await
        .map_err(storage("save_exchange_receipt"))?;
    tx.commit().await.map_err(storage("commit_exchange"))?;
    let owner = crate::interactions::Owner {
        subject: receipt["subject"].as_str().unwrap_or(app).to_owned(),
        application: app.clone(),
    };
    receipt["token"] = json!(token);
    let mut out = response(receipt);
    out.extensions_mut().insert(Issuance {
        tenant: tenant.clone(),
        uid: claims.sub,
        jti: claims.jti,
        owner,
    });
    Ok(out)
}

// Always consult the shared issuance row. A change to the owner or a key
// rotation leaves a fitting token usable. A narrowed ceiling takes effect
// on the next request, including on another replica. Returns the application
// of the token.
pub(crate) async fn check_live(
    state: &AppState,
    access: &munarium_access::AccessCtx,
) -> Result<String> {
    let mut db = pool(state)?
        .acquire()
        .await
        .map_err(storage("read_live_grant"))?;
    check_live_on(state, access, &mut db).await
}

/// Use the caller's transaction when the issuance, registration and grant
/// policy must remain current until an answer has been recorded.
pub(crate) async fn check_live_on(
    state: &AppState,
    access: &munarium_access::AccessCtx,
    db: &mut PgConnection,
) -> Result<String> {
    let tenant = &access.tenant_id;
    let jti = &access.jti;
    let row = store::live::<Registration>(&mut *db, tenant, jti)
        .await
        .map_err(storage("read_live_grant"))?
        .ok_or_else(refused)?;
    let registration = &row.registration.0;
    let rights = Rights {
        scopes: &row.scopes,
        level: row.access_level,
        compartments: &row.compartments,
        runbooks: &row.runbook_refs,
        seconds: u64::try_from(row.application_ttl).map_err(|_| refused())?,
    };
    if access.uid == row.uid {
        let application = row.application_id.clone();
        let subject = row.grant_subject.clone();
        crate::interactions::client::checked(
            access,
            crate::interactions::Owner {
                subject: subject.unwrap_or_else(|| application.clone()),
                application,
            },
        );
    }
    let delegated = jti.starts_with("grant-");
    if delegated != row.grant_kind.is_some()
        || access.uid != row.uid
        || (!delegated && (registration.grant_kind.is_some() || access.uid != row.application_id))
        || access.level != rights.level
        || access.compartments != rights.compartments
        || access.scopes != rights.scopes
        || access.runbooks.as_deref() != Some(rights.runbooks)
        || access.mcp_sets.is_some()
    {
        return Err(refused());
    }
    let (reason, event) = if row.revoked || row.state == "revoked" {
        (revoked(), "token_refused_revoked")
    } else if row.state == "suspended" {
        (suspended(), "token_refused_suspended")
    } else if row.expired {
        (expired(), "token_refused_expired")
    } else if delegated && !grant::permits(state, access, &row, &rights) {
        (
            KernelError::Forbidden("grant authority changed or review overdue".into()),
            "grant_refused_policy",
        )
    } else if !registration.permits(&rights) {
        (
            KernelError::Forbidden("issued rights exceed the application registration".into()),
            "token_refused_rights",
        )
    } else {
        return Ok(row.application_id);
    };
    store::count_token_refusal(db, tenant, jti, event)
        .await
        .map_err(storage("count_token_refusal"))?;
    Err(reason)
}

#[cfg(test)]
#[tokio::test]
async fn application_storage_error_reports_only_operation_and_code() {
    use std::sync::Mutex;
    #[derive(Clone, Default)]
    struct Log(Arc<Mutex<Vec<u8>>>);
    impl std::io::Write for Log {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
        eprintln!("Application logging test NOT RUN. MUNARIUM_TEST_DATABASE_URL is unset.");
        return;
    };
    let db = sqlx::PgPool::connect(&url).await.unwrap();
    let err = sqlx::query("SELECT $1::text::integer")
        .bind("private-fixture-value")
        .execute(&db)
        .await
        .unwrap_err();
    let log = Log::default();
    let sink = log.clone();
    let subscriber = tracing_subscriber::fmt()
        .without_time()
        .with_ansi(false)
        .with_writer(move || sink.clone())
        .finish();
    tracing::subscriber::with_default(subscriber, || {
        for error in [err, sqlx::Error::Protocol("private-connection-text".into())] {
            assert!(matches!(
                storage("read_live_grant")(error),
                KernelError::Storage(_)
            ));
        }
    });
    let text = String::from_utf8(log.0.lock().unwrap().clone()).unwrap();
    assert!(text.contains("22P02") && text.contains("read_live_grant"));
    assert!(text.contains("protocol"));
    assert!(!text.contains("private-") && !text.contains(&url));
}

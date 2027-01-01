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
use rights::Rights;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::{PgConnection, Row};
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

struct Operation<'a> {
    tenant: &'a str,
    actor: &'a str,
    operation: &'a str,
}
impl Operation<'_> {
    // The unique row serializes even two simultaneous first attempts. An
    // uncommitted placeholder disappears if the operation fails.
    async fn begin(
        &self,
        db: &mut PgConnection,
        request: &impl Serialize,
    ) -> Result<Option<Value>> {
        if !text(self.operation) {
            return Err(invalid());
        }
        let fingerprint = request_hash(&serde_json::to_vec(request).map_err(|_| invalid())?);
        let created = sqlx::query(
            "INSERT INTO application_operations(tenant_id,actor,operation_id,fingerprint,receipt)
            VALUES($1,$2,$3,$4,'{}') ON CONFLICT DO NOTHING",
        )
        .bind(self.tenant)
        .bind(self.actor)
        .bind(self.operation)
        .bind(&fingerprint)
        .execute(&mut *db)
        .await
        .map_err(storage("reserve_operation"))?;
        if created.rows_affected() == 1 {
            return Ok(None);
        }
        self.replay(db, &fingerprint).await
    }

    async fn replay(&self, db: &mut PgConnection, fingerprint: &str) -> Result<Option<Value>> {
        let row: Option<(String, Value)> = sqlx::query_as(
            "SELECT fingerprint,receipt FROM application_operations
            WHERE tenant_id=$1 AND actor=$2 AND operation_id=$3",
        )
        .bind(self.tenant)
        .bind(self.actor)
        .bind(self.operation)
        .fetch_optional(db)
        .await
        .map_err(storage("read_receipt"))?;
        let Some((prior, receipt)) = row else {
            return Ok(None);
        };
        if fingerprint != prior {
            return Err(KernelError::IdempotencyMismatch);
        }
        Ok(Some(receipt))
    }
    async fn finish(&self, db: &mut PgConnection, receipt: &Value) -> Result<()> {
        sqlx::query("UPDATE application_operations SET receipt=$4 WHERE tenant_id=$1 AND actor=$2 AND operation_id=$3")
            .bind(self.tenant).bind(self.actor).bind(self.operation).bind(receipt).execute(db).await.map_err(storage("save_receipt"))?;
        Ok(())
    }
    async fn audit_grant(
        &self,
        db: &mut PgConnection,
        revision: i64,
        event: &str,
        receipt: &Value,
        request_id: &str,
    ) -> Result<()> {
        sqlx::query("INSERT INTO application_audit(tenant_id,application_id,revision,actor,event,operation_id,key_id,jti,signing_id,request_id,grant_subject)
            SELECT $1,$2,$3,$2,$4,$5,$6,$7,$8,$9,grant_subject FROM access_tokens
            WHERE tenant_id=$1 AND application_id=$2 AND jti=$7")
            .bind(self.tenant).bind(self.actor).bind(revision).bind(event).bind(self.operation)
            .bind(receipt["key_id"].as_str()).bind(receipt["jti"].as_str()).bind(receipt["signing_id"].as_str())
            .bind(request_id).execute(db).await.map_err(storage("audit_grant"))?;
        Ok(())
    }

    async fn audit(
        &self,
        db: &mut PgConnection,
        app: &str,
        revision: i64,
        event: &str,
        receipt: &Value,
    ) -> Result<()> {
        sqlx::query("INSERT INTO application_audit(tenant_id,application_id,revision,actor,event,operation_id,key_id,jti,signing_id)
            VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9)")
            .bind(self.tenant).bind(app).bind(revision).bind(self.actor).bind(event).bind(self.operation)
            .bind(receipt["key_id"].as_str().or(receipt["workload_id"].as_str())).bind(receipt["jti"].as_str()).bind(receipt["signing_id"].as_str())
            .execute(db).await.map_err(storage("audit_operation"))?;
        Ok(())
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
            let keys:Vec<Value>=sqlx::query_scalar("SELECT jsonb_build_object('key_id',key_id,'expires_at',extract(epoch from expires_at)::bigint,
                'last_used_at',last_used_at,'revoked_at',revoked_at) FROM application_keys
                WHERE tenant_id=$1 AND application_id=$2 ORDER BY key_id")
                .bind(tenant).bind(application_id).fetch_all(&mut **tx).await.map_err(storage("list_keys"))?;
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
    let op = Operation {
        tenant,
        actor,
        operation: operation_id,
    };
    if let Some(receipt) = op.begin(tx, &command).await? {
        return Ok(receipt);
    }
    let mut receipt = json!({"application_id":app,"operation_id":operation_id});
    let mut secret = None;
    let (revision, event) = if let ApplicationCommand::Register { registration, .. } = &command {
        registration.validate()?;
        sqlx::query("INSERT INTO application_registrations(tenant_id,application_id,created_by,registration,expires_at)
            VALUES($1,$2,$3,$4,to_timestamp($5))").bind(tenant).bind(app).bind(actor)
            .bind(sqlx::types::Json(registration)).bind(registration.expires_at as f64)
            .execute(&mut **tx).await.map_err(storage("register_application"))?;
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
                let count: i64 = sqlx::query_scalar(
                    "SELECT count(*) FROM application_keys WHERE tenant_id=$1 AND application_id=$2
                    AND revoked_at IS NULL AND expires_at>clock_timestamp()",
                )
                .bind(tenant)
                .bind(app)
                .fetch_one(&mut **tx)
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
                sqlx::query("INSERT INTO application_keys(tenant_id,application_id,key_id,digest,expires_at)
                    VALUES($1,$2,$3,$4,to_timestamp($5))").bind(tenant).bind(app).bind(&key_id)
                    .bind(request_hash(key.as_bytes())).bind(*expires_at as f64).execute(&mut **tx).await.map_err(storage("issue_key"))?;
                secret = Some(key);
                receipt["key_id"] = json!(key_id);
                receipt["expires_at"] = json!(expires_at);
                (row.revision, "key_issued")
            }
            ApplicationCommand::RevokeKey { key_id, .. } => {
                let update = sqlx::query(
                    "UPDATE application_keys SET revoked_at=COALESCE(revoked_at,clock_timestamp())
                    WHERE tenant_id=$1 AND application_id=$2 AND key_id=$3",
                )
                .bind(tenant)
                .bind(app)
                .bind(key_id)
                .execute(&mut **tx)
                .await
                .map_err(storage("revoke_key"))?;
                if update.rows_affected() != 1 {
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
                let (key_id,signing_id,issued_at_revision):(String,String,i64)=sqlx::query_as("UPDATE access_tokens SET revoked_at=COALESCE(revoked_at,clock_timestamp())
                    WHERE tenant_id=$1 AND application_id=$2 AND jti=$3 RETURNING application_key_id,signing_id,application_revision")
                    .bind(tenant).bind(app).bind(jti).fetch_optional(&mut **tx).await.map_err(storage("revoke_token"))?.ok_or_else(missing)?;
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
                sqlx::query("UPDATE application_registrations SET registration=$3, expires_at=to_timestamp($4), revision=revision+1
                    WHERE tenant_id=$1 AND application_id=$2").bind(tenant).bind(app)
                    .bind(sqlx::types::Json(registration)).bind(registration.expires_at as f64).execute(&mut **tx).await.map_err(storage("replace_registration"))?;
                (row.revision + 1, "updated")
            }
            ApplicationCommand::SetState {
                state, revision, ..
            } => {
                row.can_change(*revision)?;
                if !matches!(state.as_str(), "active" | "suspended" | "revoked") {
                    return Err(invalid().into());
                }
                sqlx::query(
                    "UPDATE application_registrations SET state=$3, revision=revision+1
                    WHERE tenant_id=$1 AND application_id=$2",
                )
                .bind(tenant)
                .bind(app)
                .bind(state)
                .execute(&mut **tx)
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

#[derive(sqlx::FromRow)]
struct Current {
    registration: sqlx::types::Json<Registration>,
    revision: i64,
    state: String,
    expired: bool,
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
    sqlx::query_as(
        "SELECT registration,revision,state,expires_at<=clock_timestamp() AS expired
        FROM application_registrations WHERE tenant_id=$1 AND application_id=$2 FOR UPDATE",
    )
    .bind(tenant)
    .bind(app)
    .fetch_optional(db)
    .await
    .map_err(storage("lock_registration"))?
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
    sqlx::query(
            "INSERT INTO application_audit
                (tenant_id,application_id,revision,actor,event,key_id,recorded_at,refusal_window)
             VALUES ($1,$2,$3,$6,$4,$5,statement_timestamp(),date_bin('5 minutes',statement_timestamp(),timestamptz 'epoch'))
             ON CONFLICT (tenant_id,application_id,event,refusal_window)
             WHERE jti IS NULL AND refusal_window IS NOT NULL
             DO UPDATE SET attempt_count=application_audit.attempt_count+1"
        ).bind(tenant).bind(app).bind(revision).bind(event).bind(sample).bind(actor)
          .execute(db).await.map_err(storage("count_exchange_refusal"))?;
    Ok(())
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
        let row = sqlx::query(
            "SELECT r.revision, r.state, r.registration->>'grant_kind' AS mode, r.expires_at<=clock_timestamp() AS expired,
                    k.digest, k.revoked_at IS NOT NULL AS key_revoked, k.expires_at<=clock_timestamp() AS key_expired
             FROM application_registrations r
             LEFT JOIN application_keys k ON k.tenant_id=r.tenant_id
               AND k.application_id=r.application_id AND k.key_id=$3
             WHERE r.tenant_id=$1 AND r.application_id=$2",
        )
        .bind(tenant).bind(app).bind(key_id)
        .fetch_optional(db).await.map_err(storage("read_application_key"))?.ok_or_else(refused)?;
        let digest = request_hash(key.as_bytes());
        let revision = row.get("revision");
        let stored = row.get::<Option<String>, _>("digest");
        if !stored
            .as_deref()
            .is_some_and(|hash| crate::state::constant_time_eq(hash, &digest))
        {
            let event = if stored.is_some() {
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
            mode: row.get("mode"),
            revision,
        };
        if let Err(e) = active(
            row.get("key_revoked"),
            row.get("key_expired"),
            row.get("state"),
            row.get("expired"),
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
        state.quotas.charge(state, self.tenant, self.app).await?;
        let db = pool(state)?;
        let mut tx = db.begin().await.map_err(storage("begin_exchange"))?;
        let row = match lock_registration(&mut tx, self.tenant, self.app).await {
            Err(KernelError::NotFound { .. }) => return Err(refused().into()),
            other => other?,
        };
        let (is_revoked, is_expired) = match &self.credential {
            Credential::Key(digest) => {
                let (current_digest, is_revoked, is_expired): (String, bool, bool) =
                    sqlx::query_as(
                        "SELECT digest, revoked_at IS NOT NULL, expires_at<=clock_timestamp()
                        FROM application_keys WHERE tenant_id=$1 AND application_id=$2 AND key_id=$3",
                    )
                    .bind(self.tenant)
                    .bind(self.app)
                    .bind(&*self.key_id)
                    .fetch_optional(&mut *tx)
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
    let op = Operation {
        tenant,
        actor: if req.grant.is_some() { app } else { key_id },
        operation: &req.operation_id,
    };
    if !text(&req.operation_id) {
        return Err(invalid().into());
    }
    let fingerprint = request_hash(&serde_json::to_vec(&req).map_err(|_| invalid())?);
    // An earlier receipt can be recovered even when the issuer is offline.
    // Only a locked recheck of the key can release the public response.
    let grant = if let Some(request) = &req.grant {
        let prior=sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT 1 FROM application_operations WHERE tenant_id=$1 AND actor=$2 AND operation_id=$3)")
            .bind(tenant).bind(app).bind(&req.operation_id).fetch_one(db).await.map_err(storage("find_grant_receipt"))?;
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
    let inserted=sqlx::query("INSERT INTO access_tokens(tenant_id,jti,uid,access_level,compartments,scopes,runbook_refs,issued_by,expires_at,
        application_id,application_revision,application_key_id,signing_id,application_ttl,
        grant_kind,grant_subject,grant_issuer,grant_owner,grant_purpose,grant_rule,grant_revision,grant_proof_digest)
        VALUES($1,$2,$3,$4,$5,$6,$7,$8,to_timestamp($9),$10,$11,$8,$12,$13,$14,$15,$16,$17,$18,$19,$20,$21)
        ON CONFLICT (grant_proof_digest) WHERE grant_proof_digest IS NOT NULL DO NOTHING")
        .bind(tenant).bind(&claims.jti).bind(&claims.sub).bind(claims.lvl).bind(&claims.cmp).bind(&claims.scopes)
        .bind(&claims.rb).bind(key_id).bind(claims.exp as f64).bind(app).bind(row.revision).bind(signing_id).bind(claims.exp-claims.iat)
        .bind(g.map(|g|g.kind)).bind(g.map(|g|&g.subject)).bind(g.and_then(|g|g.issuer.as_deref()))
        .bind(g.and_then(|g|g.owner)).bind(g.map(|g|&g.rule.purpose)).bind(g.map(|g|&g.rule.id))
        .bind(g.map(|g|g.policy.revision)).bind(g.and_then(|g|g.proof.as_deref()))
        .execute(&mut *tx).await.map_err(storage("issue_application_token"))?;
    if inserted.rows_affected() != 1 {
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
        Credential::Key(_) => sqlx::query(
            "UPDATE application_keys SET last_used_at=clock_timestamp()
            WHERE tenant_id=$1 AND application_id=$2 AND key_id=$3 AND
            (last_used_at IS NULL OR last_used_at<=clock_timestamp()-interval '5 minutes')",
        )
        .bind(tenant)
        .bind(app)
        .bind(key_id)
        .execute(&mut *tx)
        .await
        .map(|_| ()),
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
    sqlx::query(
        "INSERT INTO application_operations(tenant_id,actor,operation_id,fingerprint,receipt)
        VALUES($1,$2,$3,$4,$5)",
    )
    .bind(tenant)
    .bind(op.actor)
    .bind(&req.operation_id)
    .bind(fingerprint)
    .bind(&receipt)
    .execute(&mut *tx)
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
    let row = sqlx::query(
        "SELECT t.application_id,t.application_revision,t.application_key_id,t.signing_id,
        t.access_level,t.scopes,t.compartments,t.runbook_refs,t.application_ttl,t.uid,
        t.grant_kind,t.grant_subject,t.grant_issuer,t.grant_rule,t.grant_purpose,t.grant_revision,
        r.revision AS current_revision,p.revision AS policy_revision,p.digest AS policy_digest,
        floor(extract(epoch from clock_timestamp()))::bigint AS now_seconds,
        t.revoked_at IS NOT NULL AS revoked,
        t.expires_at<=clock_timestamp() OR r.expires_at<=clock_timestamp() AS expired,
        r.state, r.registration
        FROM access_tokens t JOIN application_registrations r USING (tenant_id,application_id)
        LEFT JOIN application_grant_policies p ON p.tenant_id=t.tenant_id
        WHERE t.tenant_id=$1 AND t.jti=$2",
    )
    .bind(tenant)
    .bind(jti)
    .fetch_optional(&mut *db)
    .await
    .map_err(storage("read_live_grant"))?
    .ok_or_else(refused)?;
    let registration: sqlx::types::Json<Registration> = row
        .try_get("registration")
        .map_err(storage("decode_live_grant"))?;
    let rights = Rights {
        scopes: &row
            .try_get::<Vec<String>, _>("scopes")
            .map_err(storage("decode_live_grant"))?,
        level: row
            .try_get("access_level")
            .map_err(storage("decode_live_grant"))?,
        compartments: &row
            .try_get::<Vec<String>, _>("compartments")
            .map_err(storage("decode_live_grant"))?,
        runbooks: &row
            .try_get::<Vec<String>, _>("runbook_refs")
            .map_err(storage("decode_live_grant"))?,
        seconds: u64::try_from(
            row.try_get::<i64, _>("application_ttl")
                .map_err(storage("decode_live_grant"))?,
        )
        .map_err(|_| refused())?,
    };
    if access.uid == row.get::<&str, _>("uid") {
        let application: String = row
            .try_get("application_id")
            .map_err(storage("decode_live_grant"))?;
        let subject = row
            .try_get::<Option<String>, _>("grant_subject")
            .map_err(storage("decode_live_grant"))?;
        crate::interactions::client::checked(
            access,
            crate::interactions::Owner {
                subject: subject.unwrap_or_else(|| application.clone()),
                application,
            },
        );
    }
    let delegated = jti.starts_with("grant-");
    if delegated != row.get::<Option<&str>, _>("grant_kind").is_some()
        || access.uid != row.get::<&str, _>("uid")
        || (!delegated
            && (registration.grant_kind.is_some()
                || access.uid != row.get::<&str, _>("application_id")))
        || access.level != rights.level
        || access.compartments != rights.compartments
        || access.scopes != rights.scopes
        || access.runbooks.as_deref() != Some(rights.runbooks)
        || access.mcp_sets.is_some()
    {
        return Err(refused());
    }
    let (reason, event) = if row
        .try_get::<bool, _>("revoked")
        .map_err(storage("decode_live_grant"))?
        || row
            .try_get::<String, _>("state")
            .map_err(storage("decode_live_grant"))?
            == "revoked"
    {
        (revoked(), "token_refused_revoked")
    } else if row
        .try_get::<String, _>("state")
        .map_err(storage("decode_live_grant"))?
        == "suspended"
    {
        (suspended(), "token_refused_suspended")
    } else if row
        .try_get::<bool, _>("expired")
        .map_err(storage("decode_live_grant"))?
    {
        (expired(), "token_refused_expired")
    } else if delegated && !grant::permits(state, access, &row, &registration, &rights) {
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
        return row
            .try_get("application_id")
            .map_err(storage("decode_live_grant"));
    };
    sqlx::query("INSERT INTO application_audit
        (tenant_id,application_id,revision,key_id,jti,signing_id,actor,event,grant_subject,recorded_at,refusal_window)
        SELECT tenant_id,application_id,application_revision,application_key_id,jti,signing_id,uid,$3,grant_subject,statement_timestamp(),
               date_bin('5 minutes',statement_timestamp(),timestamptz 'epoch')
        FROM access_tokens WHERE tenant_id=$1 AND jti=$2
        ON CONFLICT (tenant_id,jti,event,refusal_window)
        WHERE jti IS NOT NULL AND refusal_window IS NOT NULL
        DO UPDATE SET attempt_count=application_audit.attempt_count+1")
        .bind(tenant).bind(jti).bind(event).execute(db).await.map_err(storage("count_token_refusal"))?;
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

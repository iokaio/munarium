// SPDX-License-Identifier: Apache-2.0
//! Tenant-scoped records for attempted console actions. The writer accepts
//! verified actor attributes and typed targets, never request forms.

use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex, MutexGuard},
    time::Instant,
};

use axum::{
    extract::{Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use chrono::{DateTime, Utc};
use munarium_core::{KernelError, Result};
use sqlx::PgPool;
use uuid::Uuid;

use crate::{
    dashboard::{AdminCtx, Operator, SignInKind},
    error::ApiError,
    metrics::Metrics,
    state::{AppState, TenantCtx},
};

#[derive(Clone, Copy)]
pub(crate) enum ServerAction<'a> {
    Review(&'a str),
    TokenIssue,
    TokenRevoke(&'a str),
    SessionRevoke(&'a str),
    StepApprove(&'a str, usize),
    CollectionIndexActivate(&'a str),
    InferenceEnroll(&'a str),
    InferenceRollback(&'a str),
    InferenceCheck(Option<&'a str>),
    InferenceProbe(Option<&'a str>),
    Matrix {
        action: &'static str,
        target: &'a str,
        decision: Option<(&'a str, Option<&'a str>)>,
    },
    SignIn,
    SignOut,
    SignInRefused,
    MatrixAuthor {
        action: MatrixAuthorAction,
        target: Option<&'a str>,
        decision: Option<(&'a str, Option<&'a str>)>,
    },
    McpToolSetAttempt,
    McpToolSet {
        action: McpToolSetAuditAction,
        target: Option<&'a str>,
        decision: Option<(&'a str, Option<&'a str>)>,
    },
}

#[derive(Clone, Copy)]
pub(crate) enum McpToolSetAuditAction {
    Create,
    Update,
    Enable,
    Disable,
    Retire,
}

impl McpToolSetAuditAction {
    pub(crate) fn key(self) -> &'static str {
        match self {
            Self::Create => "mcp.tool-set.create",
            Self::Update => "mcp.tool-set.update",
            Self::Enable => "mcp.tool-set.enable",
            Self::Disable => "mcp.tool-set.disable",
            Self::Retire => "mcp.tool-set.retire",
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) enum MatrixAuthorAction {
    Seed,
    Validate,
    Export,
    Apply,
}

impl MatrixAuthorAction {
    pub(crate) fn key(self) -> &'static str {
        match self {
            Self::Seed => "matrix.source.introspect",
            Self::Validate => "matrix.asset.validate",
            Self::Export => "matrix.asset.export",
            Self::Apply => "matrix.asset.apply",
        }
    }
}

impl ServerAction<'_> {
    fn fields(self) -> (&'static str, Option<String>) {
        match self {
            Self::Review(id) => {
                let valid = id.split_once('-').is_some_and(|(kind, key)| match kind {
                    "flag" | "proposal" | "finding" | "certification" | "answer" => {
                        key.parse::<i64>().is_ok_and(|n| n > 0)
                    }
                    "dispute" => key
                        .strip_prefix("claim-")
                        .is_some_and(|s| Uuid::parse_str(s).is_ok()),
                    _ => false,
                });
                ("review.change", valid.then(|| id.to_owned()))
            }
            Self::TokenIssue => ("token.issue", None),
            Self::TokenRevoke(id) => ("token.revoke", public_id(id, "tok-")),
            Self::SessionRevoke(id) => ("console-session.revoke", public_id(id, "cs-")),
            Self::StepApprove(id, ordinal) => (
                "run.step.approve",
                public_id(id, "run-").map(|id| format!("{id}/{ordinal}")),
            ),
            Self::InferenceCheck(target) => ("inference.check", target.map(str::to_owned)),
            Self::CollectionIndexActivate(id) => {
                ("collection.index.activate", public_id(id, "col-"))
            }
            Self::InferenceEnroll(id) => ("inference.enroll", public_id(id, "col-")),
            Self::InferenceRollback(id) => ("inference.rollback", public_id(id, "col-")),
            Self::InferenceProbe(target) => ("inference.probe", target.map(str::to_owned)),
            Self::Matrix { action, target, .. } => (action, Some(target.to_owned())),
            Self::SignIn => ("sign-in", None),
            Self::SignOut => ("sign-out", None),
            Self::SignInRefused => ("sign-in.refused", None),
            Self::MatrixAuthor { action, target, .. } => (action.key(), target.map(str::to_owned)),
            Self::McpToolSetAttempt => ("mcp.tool-set.change", None),
            Self::McpToolSet { action, target, .. } => (
                action.key(),
                target
                    .filter(|name| munarium_access::is_valid_mcp_set_name(name))
                    .map(str::to_owned),
            ),
        }
    }
}

fn public_id(value: &str, prefix: &str) -> Option<String> {
    // The path is untrusted. Only accept the format of a server-issued
    // identifier, never an arbitrary string or a session cookie handle.
    let suffix = value.strip_prefix(prefix)?;
    (suffix.len() == 32 && Uuid::parse_str(suffix).is_ok()).then(|| value.to_owned())
}

#[derive(Clone, Copy)]
pub(crate) enum SignInRefusal {
    InvalidToken,
    UnverifiableIdentity,
    UnmappedIdentity,
    GroupOverage,
}

pub(crate) fn record_unscoped_signin_refusal(
    metrics: &Metrics,
    reason: SignInRefusal,
    diagnostic: &'static str,
) {
    record_signin_refusal(metrics, reason, diagnostic, None);
}

pub(crate) fn record_signin_refusal(
    metrics: &Metrics,
    reason: SignInRefusal,
    diagnostic: &'static str,
    request_id: Option<Uuid>,
) {
    let reason = match reason {
        SignInRefusal::InvalidToken => "invalid-token",
        SignInRefusal::UnverifiableIdentity => "unverifiable-identity",
        SignInRefusal::UnmappedIdentity => "unmapped-identity",
        SignInRefusal::GroupOverage => "group-overage",
    };
    tracing::warn!(
        reason,
        diagnostic,
        request_id=?request_id,
        "console sign-in refused before tenant verification"
    );
    metrics.inc(
        "munarium_console_signin_refused_total",
        crate::metrics::labels(&[("reason", reason)]),
    );
}

#[derive(Clone, Debug, serde::Serialize, sqlx::FromRow, utoipa::ToSchema)]
pub(crate) struct ConsoleAction {
    tenant_id: String,
    pub(crate) id: Uuid,
    pub(crate) at: DateTime<Utc>,
    instance_id: String,
    session_id: Option<String>,
    pub(crate) auth_kind: String,
    issuer: Option<String>,
    pub(crate) subject: Option<String>,
    pub(crate) display_name: Option<String>,
    pub(crate) product: String,
    pub(crate) action: String,
    pub(crate) target: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) decision_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) reason: Option<String>,
    pub(crate) outcome: String,
    pub(crate) refusal_code: Option<String>,
    detail: Option<String>,
    duration_ms: Option<i64>,
}

type Key = (DateTime<Utc>, Uuid);

impl ConsoleAction {
    fn key(&self) -> Key {
        (self.at, self.id)
    }
}

type MemoryRows = BTreeMap<String, BTreeMap<Key, ConsoleAction>>;

/// The records of one replica's console actions and the facts of the replica
/// that every record names.
pub(crate) struct Records {
    /// Absent with the memory store, which keeps the rows in `memory`.
    pool: Option<PgPool>,
    memory: Mutex<MemoryRows>,
    instance_id: String,
    /// Whether an identity provider signs operators in. A token is then the
    /// exception and is recorded as such.
    provider: bool,
}

impl Records {
    pub(crate) fn new(pool: Option<PgPool>, instance_id: String, provider: bool) -> Self {
        Self {
            pool,
            memory: Default::default(),
            instance_id,
            provider,
        }
    }

    fn lock(&self) -> Result<MutexGuard<'_, MemoryRows>> {
        self.memory.lock().map_err(|_| audit_unavailable())
    }
}

pub(crate) struct Attempt {
    tenant_id: String,
    key: Key,
    started: Instant,
}

pub(crate) enum Completion {
    Ok,
    Issued(String),
    Refused(&'static str),
    MatrixRefused(String),
    Unreachable(&'static str),
    Failed,
    Unknown,
}

impl Completion {
    pub(crate) fn from_error(error: &KernelError) -> Self {
        match error {
            KernelError::Unauthenticated(_) => Self::Refused("unauthenticated"),
            KernelError::Forbidden(_) => Self::Refused("forbidden"),
            KernelError::NotFound { .. } => Self::Refused("not-found"),
            KernelError::InvalidInput(_) => Self::Refused("invalid-input"),
            _ => Self::Failed,
        }
    }

    pub(crate) fn respond(self, response: Response) -> (Self, Response) {
        (self, response)
    }
}

impl Records {
    /// Begin before running checks or making a change. S-06 may also use this
    /// after a tenant is verified, including for a refused sign-in.
    pub(crate) async fn begin(
        &self,
        tenant: &TenantCtx,
        session_id: Option<&str>,
        sign_in: SignInKind,
        operator: Option<&Operator>,
        action: ServerAction<'_>,
    ) -> Result<Attempt> {
        let started = Instant::now();
        let now = Utc::now();
        let (action_key, target) = action.fields();
        #[cfg(test)]
        assert!(
            crate::audit_export::known_action(action_key),
            "unlisted console action {action_key}"
        );
        let decision = match action {
            ServerAction::Matrix { decision, .. }
            | ServerAction::MatrixAuthor { decision, .. }
            | ServerAction::McpToolSet { decision, .. } => decision,
            _ => None,
        };
        let row = ConsoleAction {
            tenant_id: tenant.tenant_id.clone(),
            id: Uuid::now_v7(),
            // PostgreSQL stores timestamps at microsecond resolution.
            at: DateTime::from_timestamp_micros(now.timestamp_micros()).unwrap_or(now),
            instance_id: self.instance_id.clone(),
            session_id: session_id.and_then(|id| public_id(id, "cs-")),
            auth_kind: if sign_in == SignInKind::Token && self.provider {
                "break-glass"
            } else {
                sign_in.as_str()
            }
            .into(),
            issuer: operator.map(|o| o.issuer.clone()),
            subject: operator.map(|o| o.subject.clone()),
            display_name: operator.map(|o| o.display.clone()),
            product: match action {
                ServerAction::InferenceCheck(_)
                | ServerAction::InferenceProbe(_)
                | ServerAction::InferenceEnroll(_)
                | ServerAction::InferenceRollback(_) => "inference",
                ServerAction::Matrix { .. } | ServerAction::MatrixAuthor { .. } => "matrix",
                _ => "server",
            }
            .into(),
            action: action_key.into(),
            target,
            decision_id: decision.map(|(id, _)| id.to_owned()),
            reason: decision.and_then(|(_, reason)| reason.map(str::to_owned)),
            outcome: "unknown".into(),
            refusal_code: None,
            detail: None,
            duration_ms: None,
        };
        let key = row.key();
        let tenant_id = row.tenant_id.clone();
        if let Some(pool) = &self.pool {
            let (auth_kind, token_sign_in_kind) = match row.auth_kind.as_str() {
                kind @ ("bootstrap" | "break-glass") => ("token", Some(kind)),
                "oidc" => ("proxy", None),
                kind => (kind, None),
            };
            sqlx::query(
                "WITH recorded AS (
                 INSERT INTO console_actions (tenant_id, id, at, instance_id, session_id,
                     auth_kind, issuer, subject, display_name, product, action, target, outcome, token_sign_in_kind, decision_id, reason)
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, 'unknown', $13, $14, $15)
                 RETURNING tenant_id, id)
                 INSERT INTO console_oidc_actions (tenant_id, id)
                 SELECT tenant_id, id FROM recorded WHERE $16",
            )
            .bind(&row.tenant_id)
            .bind(row.id)
            .bind(row.at)
            .bind(&row.instance_id)
            .bind(&row.session_id)
            .bind(auth_kind)
            .bind(&row.issuer)
            .bind(&row.subject)
            .bind(&row.display_name)
            .bind(&row.product)
            .bind(&row.action)
            .bind(&row.target)
            .bind(token_sign_in_kind)
            .bind(&row.decision_id)
            .bind(&row.reason)
            .bind(sign_in == SignInKind::Oidc)
            .execute(pool)
            .await
            .map_err(|_| audit_unavailable())?;
        } else {
            self.lock()?
                .entry(tenant_id.clone())
                .or_default()
                .insert(key, row);
        }
        Ok(Attempt {
            tenant_id,
            key,
            started,
        })
    }
}

impl Attempt {
    pub(crate) fn id(&self) -> Uuid {
        self.key.1
    }

    /// Finish only the row opened by this attempt. Storage failures leave
    /// the initial outcome visible for investigation.
    pub(crate) async fn finish(self, records: &Records, completion: Completion) -> Result<()> {
        let (outcome, code, target) = match &completion {
            Completion::Ok => ("ok", None, None),
            Completion::Issued(jti) => ("ok", None, public_id(jti, "tok-")),
            Completion::Refused(code) => ("refused", Some(*code), None),
            Completion::MatrixRefused(code) => ("refused", Some(code.as_str()), None),
            Completion::Unreachable(code) => ("unreachable", Some(*code), None),
            Completion::Failed => ("failed", None, None),
            Completion::Unknown => ("unknown", None, None),
        };
        let duration = i64::try_from(self.started.elapsed().as_millis()).unwrap_or(i64::MAX);
        if let Some(pool) = &records.pool {
            let updated = sqlx::query(
                "UPDATE console_actions SET outcome = $3, refusal_code = $4, duration_ms = $5,
                     target = COALESCE($6, target)
                 WHERE tenant_id = $1 AND id = $2 AND outcome = 'unknown'",
            )
            .bind(&self.tenant_id)
            .bind(self.key.1)
            .bind(outcome)
            .bind(code)
            .bind(duration)
            .bind(&target)
            .execute(pool)
            .await
            .map_err(|_| audit_unavailable())?;
            if updated.rows_affected() != 1 {
                return Err(KernelError::Storage(
                    "console action attempt is missing".into(),
                ));
            }
        } else {
            let mut audit = records.lock()?;
            let row = audit
                .get_mut(&self.tenant_id)
                .and_then(|rows| rows.get_mut(&self.key))
                .ok_or_else(|| KernelError::Storage("console action attempt is missing".into()))?;
            row.outcome = outcome.into();
            row.refusal_code = code.map(String::from);
            row.duration_ms = Some(duration);
            if target.is_some() {
                row.target = target;
            }
        }
        Ok(())
    }

    pub(crate) async fn finish_response(
        self,
        records: &Records,
        completion: Completion,
        mut response: Response,
    ) -> Response {
        let id = self.key.1;
        if self.finish(records, completion).await.is_err() {
            tracing::error!(request_id = %id, "could not finish console action audit");
        }
        if let Ok(value) = id.to_string().parse::<axum::http::HeaderValue>() {
            response
                .headers_mut()
                .insert("x-munarium-request-id", value.clone());
            response.headers_mut().insert("x-request-id", value);
        }
        response
    }
}

fn audit_unavailable() -> KernelError {
    KernelError::Storage("console action audit store unavailable".into())
}

pub(crate) async fn record_action(
    state: &AppState,
    admin: &AdminCtx,
    action: ServerAction<'_>,
    run: impl std::future::Future<Output = (Completion, Response)>,
) -> Response {
    let attempt = match state
        .console_audit
        .begin(
            &admin.tenant,
            admin.session.as_deref(),
            admin.operator.as_ref().map_or(
                if admin.bootstrap {
                    SignInKind::Bootstrap
                } else {
                    SignInKind::Token
                },
                |o| o.sign_in,
            ),
            admin.operator.as_ref(),
            action,
        )
        .await
    {
        Ok(attempt) => attempt,
        Err(_) => {
            tracing::error!("could not begin console action audit");
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                "Console action audit is unavailable. No change was attempted.",
            )
                .into_response();
        }
    };
    // Check the concrete action, including the operation selected by a
    // multi-action form. A rejected future must never be polled.
    let (completion, response) = if !matches!(
        action,
        ServerAction::SignOut | ServerAction::McpToolSetAttempt
    ) && !admin.custom_action_allowed(action.fields().0)
    {
        Completion::Refused("permission_required").respond(StatusCode::FORBIDDEN.into_response())
    } else if let Err(e) = crate::dashboard::approvals::guard(state, action.fields().0) {
        if admin.read_only() && admin.operator.is_some() {
            Completion::Refused("permission_required")
                .respond(StatusCode::FORBIDDEN.into_response())
        } else {
            Completion::Refused("two_person_approval")
                .respond(crate::error::ApiError::from(e).into_response())
        }
    } else {
        run.await
    };
    attempt
        .finish_response(&state.console_audit, completion, response)
        .await
}

#[derive(Clone, Default, serde::Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct ReportQuery {
    /// Exact operator subject.
    pub operator: Option<String>,
    pub product: Option<String>,
    pub action: Option<String>,
    pub outcome: Option<String>,
    /// Inclusive start, RFC 3339.
    #[serde(default, deserialize_with = "parse_optional_time")]
    pub from: Option<DateTime<Utc>>,
    /// Exclusive end, RFC 3339.
    #[serde(default, deserialize_with = "parse_optional_time")]
    pub to: Option<DateTime<Utc>>,
    /// Opaque next_cursor from the preceding page.
    pub cursor: Option<String>,
    /// Fixed order at_desc_id_desc.
    pub order: Option<String>,
    /// Rows to return, 1 through 1,000. Defaults to 50.
    pub limit: Option<u16>,
}

fn parse_optional_time<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Option<DateTime<Utc>>, D::Error> {
    let time = <Option<String> as serde::Deserialize>::deserialize(deserializer)?;
    time.as_deref()
        .filter(|time| !time.is_empty())
        .map(|time| time.parse().map_err(serde::de::Error::custom))
        .transpose()
}

fn nonempty(value: &Option<String>) -> Option<&str> {
    value.as_deref().filter(|value| !value.is_empty())
}

#[derive(serde::Serialize, utoipa::ToSchema)]
pub(crate) struct Report {
    pub rows: Vec<ConsoleAction>,
    pub next_cursor: Option<String>,
}

impl Records {
    pub(crate) async fn list(&self, tenant: &str, q: &ReportQuery) -> Result<Report> {
        self.list_matching(tenant, q, None).await
    }

    pub(crate) async fn list_matching(
        &self,
        tenant: &str,
        q: &ReportQuery,
        request_id: Option<Uuid>,
    ) -> Result<Report> {
        let bound = munarium_limits::Limit::ConsoleList;
        if matches!((q.from, q.to), (Some(from), Some(to)) if from >= to) {
            return Err(KernelError::InvalidInput(
                "console action report requires from < to".into(),
            ));
        }
        let operator = nonempty(&q.operator);
        let product = nonempty(&q.product);
        let action = nonempty(&q.action);
        let outcome = nonempty(&q.outcome);
        let page = crate::report_page::PageQuery {
            limit: q.limit.map(i64::from),
            cursor: q.cursor.clone(),
            order: q.order.clone(),
        }
        .bind::<Key>(
            tenant,
            "console-actions",
            "at_desc_id_desc",
            (operator, product, action, outcome, q.from, q.to, request_id),
            bound,
            Some(bound.default_value()),
        )?;
        let cursor = page.after;
        let limit = page.size.unwrap_or(bound.default_value() as usize);
        let mut rows = if let Some(pool) = &self.pool {
            sqlx::query_as::<_, ConsoleAction>(
                "SELECT tenant_id, id, at, instance_id, session_id,
                        CASE WHEN EXISTS (SELECT FROM console_oidc_actions d
                                          WHERE d.tenant_id = console_actions.tenant_id AND d.id = console_actions.id)
                             THEN 'oidc' ELSE COALESCE(token_sign_in_kind, auth_kind) END AS auth_kind, issuer, subject,
                        display_name, product, action, target, decision_id, reason, outcome, refusal_code, detail, duration_ms
                   FROM console_actions WHERE tenant_id = $1
                    AND ($2::text IS NULL OR subject = $2)
                    AND ($3::text IS NULL OR product = $3)
                    AND ($4::text IS NULL OR action = $4)
                    AND ($5::text IS NULL OR outcome = $5)
                    AND ($6::timestamptz IS NULL OR at >= $6)
                    AND ($7::timestamptz IS NULL OR at < $7)
                    AND ($8::timestamptz IS NULL OR (at, id) < ($8, $9))
                  AND ($10::uuid IS NULL OR id = $10)
                  ORDER BY at DESC, id DESC LIMIT $11",
            )
            .bind(tenant).bind(operator).bind(product).bind(action).bind(outcome)
            .bind(q.from).bind(q.to).bind(cursor.map(|k| k.0)).bind(cursor.map(|k| k.1))
            .bind(request_id).bind((limit + 1) as i64)
            .fetch_all(pool).await.map_err(|_| audit_unavailable())?
        } else {
            self.lock()?
                .get(tenant)
                .into_iter()
                .flat_map(|rows| rows.values().rev())
                .filter(|r| {
                    request_id.is_none_or(|id| r.id == id)
                        && cursor.is_none_or(|key| r.key() < key)
                        && operator.is_none_or(|v| r.subject.as_deref() == Some(v))
                        && product.is_none_or(|v| r.product == v)
                        && action.is_none_or(|v| r.action == v)
                        && outcome.is_none_or(|v| r.outcome == v)
                        && q.from.is_none_or(|v| r.at >= v)
                        && q.to.is_none_or(|v| r.at < v)
                })
                .take(limit + 1)
                .cloned()
                .collect()
        };
        let next_cursor = page.finish(&mut rows, ConsoleAction::key)?;
        Ok(Report { rows, next_cursor })
    }
}

#[utoipa::path(get, path = "/v1/reports/console-actions",
    tag = "reports",
    params(ReportQuery),
    responses((status = 200, description = "tenant-scoped console action audit", body = Report)))]
pub(crate) async fn console_actions_report(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(query): Query<ReportQuery>,
) -> std::result::Result<Json<Report>, ApiError> {
    let tenant = crate::rest::auth_ctx(&state, &headers)?;
    tenant.require_mgmt()?;
    Ok(Json(
        state.console_audit.list(&tenant.tenant_id, &query).await?,
    ))
}

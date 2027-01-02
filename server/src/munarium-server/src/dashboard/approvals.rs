// SPDX-License-Identifier: Apache-2.0
//! The proposal is immutable. Only the decision transaction can consume it.
use super::{admin_auth, csrf_field, render, states, AdminCtx, SignInKind};
use crate::{
    applications::ApplicationCommand,
    charts::esc,
    console_oidc::Claims,
    error::CustomError,
    sign_in_settings,
    state::{request_hash, AppState},
};
use axum::{
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Redirect, Response},
    routing::get,
    Form, Router,
};
use munarium_retrieval::Activation;
use munarium_store_pg::access_tokens;
use munarium_store_pg::console_approvals::{self as store, Target};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::{PgPool, Postgres, Transaction};
use std::sync::Arc;
use uuid::Uuid;

pub(crate) const ACTIONS: &[&str] = &[
    "source.retention.deny",
    "source.retention.erase",
    "index.promote",
    "collection.index.activate",
    "shape.index.activate",
    "token.issue",
    "token.revoke",
    "console-session.revoke",
    "application.register",
    "application.replace",
    "application.set-state",
    "application.issue-key",
    "application.revoke-key",
    sign_in_settings::KEY,
];

pub(super) async fn observe(
    state: &AppState,
    handle: &str,
    claims: &Claims,
) -> munarium_core::Result<()> {
    let Some(proxy) = state.console.proxy.as_ref() else {
        return Ok(());
    };
    if proxy.mapping.approvals.is_empty() || !crate::console_sessions::well_formed(handle) {
        return Ok(());
    }
    if let Some(pool) = state.pg_pool() {
        let mut inputs = claims.mapping_inputs(&proxy.verifier.audience);
        inputs["exp"] = claims.exp.clone();
        store::observe(
            pool,
            &state.fleet.environment(),
            &crate::console_sessions::handle_digest(handle),
            &inputs,
        )
        .await?;
    }
    Ok(())
}

pub(crate) fn listed(state: &AppState, key: &str) -> bool {
    state
        .console
        .proxy
        .as_ref()
        .is_some_and(|proxy| proxy.mapping.approvals.iter().any(|k| k == key))
}

pub(crate) fn guard(state: &AppState, key: &str) -> Result<(), CustomError> {
    if listed(state, key) {
        return Err(CustomError {
            status: StatusCode::FORBIDDEN,
            code: tonic::Code::PermissionDenied,
            slug: "two-person-approval",
            title: "Two-person approval required",
            detail: format!(
                "The deployment setting approvals requires two named console operators for {key}."
            ),
        });
    }
    Ok(())
}

pub(super) fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/admin/approvals", get(queue).post(file))
        .route("/admin/approvals/{id}", get(detail).post(decide))
}

type Tx<'a> = Transaction<'a, Postgres>;
type ResultPage<T> = Result<T, StatusCode>;
const DENIED: StatusCode = StatusCode::FORBIDDEN;
const STALE: StatusCode = StatusCode::CONFLICT;
const INVALID: StatusCode = StatusCode::UNPROCESSABLE_ENTITY;
const UNAVAILABLE: StatusCode = StatusCode::SERVICE_UNAVAILABLE;

fn failure(e: munarium_core::KernelError) -> StatusCode {
    use munarium_core::KernelError::*;
    match e {
        NotFound { .. } => StatusCode::NOT_FOUND,
        Forbidden(_) => DENIED,
        InvalidInput(_) => INVALID,
        IdempotencyMismatch => STALE,
        _ => UNAVAILABLE,
    }
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "action", deny_unknown_fields)]
enum Command {
    #[serde(rename = "source.retention.deny")]
    Deny { path: String },
    #[serde(rename = "source.retention.erase")]
    Erase { path: String },
    #[serde(rename = "token.issue")]
    Issue {
        request: munarium_api_types::IssueTokenRequest,
    },
    #[serde(rename = "token.revoke")]
    Revoke { jti: String },
    #[serde(rename = "console-session.revoke")]
    Session { session_id: String },
    #[serde(rename = "index.promote")]
    Promote {
        index_version_id: String,
        expected_staged_generation: i64,
        #[serde(default)]
        expected_serving_generation: i64,
    },
    #[serde(rename = "collection.index.activate")]
    Activate {
        collection_id: String,
        index_version_id: String,
        expected_active: Option<String>,
    },
    #[serde(rename = "shape.index.activate")]
    ActivateShape {
        shape_ref: String,
        index_version_id: String,
        expected_active: Option<String>,
    },
    #[serde(rename = "application")]
    Application { request: ApplicationCommand },
    #[serde(rename = "console.sign-in-settings")]
    SignIn { settings: String },
}

impl Command {
    fn rw_target(&self) -> Option<&str> {
        match self {
            Self::Activate { collection_id, .. } => Some(collection_id),
            Self::Promote {
                index_version_id, ..
            }
            | Self::ActivateShape {
                index_version_id, ..
            } => Some(index_version_id),
            _ => None,
        }
    }

    fn key(&self) -> ResultPage<&'static str> {
        Ok(match self {
            Self::Deny { .. } => "source.retention.deny",
            Self::Erase { .. } => "source.retention.erase",
            Self::Issue { .. } => "token.issue",
            Self::Revoke { .. } => "token.revoke",
            Self::Session { .. } => "console-session.revoke",
            Self::Promote { .. } => "index.promote",
            Self::Activate { .. } => "collection.index.activate",
            Self::ActivateShape { .. } => "shape.index.activate",
            Self::Application { request } => request.approval_action().ok_or(INVALID)?,
            Self::SignIn { .. } => sign_in_settings::KEY,
        })
    }

    async fn version(&self, state: &AppState, tx: &mut Tx<'_>, tenant: &str) -> ResultPage<Value> {
        use ApplicationCommand as App;
        let target = match self {
            Self::Deny { path } | Self::Erase { path } => Target::Source(path),
            Self::Issue { .. } => Target::New,
            Self::Revoke { jti } => Target::Token(jti),
            Self::Session { session_id } => Target::Session(session_id),
            Self::Promote {
                index_version_id, ..
            } => Target::Promotion(index_version_id),
            Self::Activate {
                collection_id,
                index_version_id,
                ..
            } => {
                state
                    .retrieval_for(tenant)
                    .map_err(failure)?
                    .lock_collection_activation(tx, collection_id)
                    .await
                    .map_err(failure)?;
                Target::Activation(collection_id, index_version_id)
            }
            Self::ActivateShape {
                shape_ref,
                index_version_id,
                expected_active,
            } => {
                state
                    .retrieval_for(tenant)
                    .map_err(failure)?
                    .lock_shape_activation(tx, shape_ref)
                    .await
                    .map_err(failure)?;
                let rows = store::shape_versions(tx, tenant, shape_ref, index_version_id)
                    .await
                    .map_err(failure)?;
                if !rows.iter().any(|(id, ..)| id == index_version_id) {
                    return Err(INVALID);
                }
                let active = rows.iter().filter(|(_, active, _)| *active);
                if !active.map(|(id, ..)| id).eq(expected_active) {
                    return Err(STALE);
                }
                return Ok(json!(rows));
            }
            Self::Application { request } => match request {
                App::Register { .. } => Target::New,
                App::Replace { application_id, .. }
                | App::SetState { application_id, .. }
                | App::IssueKey { application_id, .. }
                | App::RevokeKey { application_id, .. }
                | App::BindWorkload { application_id, .. }
                | App::UnbindWorkload { application_id, .. } => Target::Application(application_id),
                App::RevokeToken {
                    application_id,
                    jti,
                    ..
                } => {
                    let app = store::version(tx, tenant, Target::Application(application_id))
                        .await
                        .map_err(failure)?;
                    let token = store::version(tx, tenant, Target::Token(jti))
                        .await
                        .map_err(failure)?;
                    return Ok(json!([app, token]));
                }
                App::Describe { .. } => return Err(INVALID),
            },
            Self::SignIn { settings } => {
                return sign_in_settings::proposal(state, tx, settings)
                    .await
                    .map_err(failure)?
                    .ok_or(INVALID);
            }
        };
        store::version(tx, tenant, target).await.map_err(failure)
    }

    async fn execute(
        self,
        state: &AppState,
        tx: &mut Tx<'_>,
        tenant: &str,
        by: &By,
    ) -> ResultPage<(Value, Option<String>)> {
        let actor = by.actor.as_str();
        let mut receipt = json!({"action":self.key()?});
        let mut secret = None;
        let erase = matches!(self, Self::Erase { .. });
        match self {
            Self::Deny { path } | Self::Erase { path } => {
                let change = if erase {
                    "deny-and-erase-pg-original"
                } else {
                    "deny"
                };
                munarium_store_pg::source_retention::change_in(tx, tenant, &path, change)
                    .await
                    .map_err(failure)?;
            }
            Self::Issue { request } => {
                let issued = state
                    .tokens
                    .issue_in(Some(tx), actor, tenant, request)
                    .await
                    .map_err(failure)?;
                receipt["jti"] = json!(issued.jti);
                receipt["expires_at"] = json!(issued.expires_at);
                secret = Some(issued.token);
            }
            Self::Revoke { jti } => {
                if !access_tokens::revoke_once(&mut **tx, tenant, &jti)
                    .await
                    .map_err(failure)?
                {
                    return Err(STALE);
                }
            }
            Self::Session { session_id } => {
                if !crate::console_sessions::revoke_in(tx, tenant, &session_id)
                    .await
                    .map_err(failure)?
                {
                    return Err(STALE);
                }
            }
            Self::Activate {
                collection_id,
                index_version_id,
                expected_active,
            } => {
                let activation = state
                    .retrieval_for(tenant)
                    .map_err(failure)?
                    .activate_collection_index_cas_in(
                        tx,
                        &collection_id,
                        &index_version_id,
                        expected_active.as_deref(),
                    )
                    .await
                    .map_err(failure)?;
                match activation {
                    Activation::Active => {}
                    Activation::Waits => receipt["waits"] = json!(true),
                    Activation::Changed => return Err(STALE),
                }
            }
            Self::ActivateShape {
                shape_ref,
                index_version_id,
                expected_active,
            } => {
                let activation = state
                    .retrieval_for(tenant)
                    .map_err(failure)?
                    .activate_index_cas_in(
                        tx,
                        &shape_ref,
                        &index_version_id,
                        expected_active.as_deref(),
                    )
                    .await
                    .map_err(failure)?;
                match activation {
                    Activation::Active => {}
                    Activation::Waits => receipt["waits"] = json!(true),
                    Activation::Changed => return Err(STALE),
                }
            }
            Self::Promote {
                index_version_id,
                expected_staged_generation,
                expected_serving_generation,
            } => {
                let binding = state
                    .artifact_catalog(tenant)
                    .map_err(failure)?
                    .promote_staged_in(
                        tx,
                        &index_version_id,
                        expected_staged_generation,
                        expected_serving_generation,
                        actor,
                        None,
                    )
                    .await
                    .map_err(failure)?;
                receipt["generation"] = json!(binding.generation);
                receipt["artifact_id"] = json!(binding.artifact_id);
            }
            Self::Application { request } => {
                let mut result = crate::applications::manage_in(tx, tenant, actor, request)
                    .await
                    .map_err(|e| e.into_response().status())?;
                if let Some(key) = result.as_object_mut().and_then(|o| o.remove("key")) {
                    secret = Some(key.as_str().ok_or(UNAVAILABLE)?.to_owned());
                }
                receipt["application"] = result;
            }
            Self::SignIn { settings } => {
                let (environment, revision, required) =
                    sign_in_settings::approve(tx, tenant, by.id, &by.people, &by.reason, &settings)
                        .await
                        .map_err(failure)?;
                receipt["settings"] = json!(settings);
                receipt["environment"] = json!(environment);
                receipt["revision"] = json!(revision);
                receipt["in_force"] = json!(required);
            }
        }
        Ok((receipt, secret))
    }
}

/// Who carries an approved command out, for the records of its target.
struct By {
    id: Uuid,
    actor: String,
    people: String,
    reason: String,
}

#[derive(Serialize, Deserialize)]
struct Person {
    session: String,
    direct: bool,
    issuer: String,
    subject: String,
    oid: Option<String>,
}

impl Person {
    fn current(admin: &AdminCtx) -> ResultPage<Self> {
        let op = admin.operator.as_ref().ok_or(DENIED)?;
        if !matches!(op.sign_in, SignInKind::Proxy | SignInKind::Oidc)
            || op.subject.trim().is_empty()
        {
            return Err(DENIED);
        }
        Ok(Self {
            session: admin.session.clone().ok_or(DENIED)?,
            direct: op.sign_in == SignInKind::Oidc,
            issuer: op.issuer.clone(),
            subject: op.subject.clone(),
            oid: None,
        })
    }

    async fn claims(&self, state: &AppState, tx: &mut Tx<'_>, tenant: &str) -> ResultPage<Claims> {
        let proxy = state.console.proxy.as_ref().ok_or(DENIED)?;
        let (idle, max) = state.console.bounds();
        let inputs = store::identity(
            tx,
            tenant,
            &self.session,
            &state.fleet.environment(),
            idle,
            max,
            self.direct,
        )
        .await
        .map_err(failure)?
        .ok_or(DENIED)?;
        if inputs["aud"] != proxy.verifier.audience
            || inputs["iss"] != proxy.verifier.issuer
            || (self.direct && proxy.direct.is_none())
        {
            return Err(DENIED);
        }
        let claims: Claims = serde_json::from_value(inputs).map_err(|_| DENIED)?;
        if claims.iss != self.issuer
            || claims.sub != self.subject
            || (!self.direct
                && claims
                    .exp
                    .as_i64()
                    .is_none_or(|expiry| expiry <= chrono::Utc::now().timestamp()))
        {
            return Err(DENIED);
        }
        Ok(claims)
    }

    async fn record(
        &self,
        tx: &mut Tx<'_>,
        admin: &AdminCtx,
        id: Uuid,
        action: &str,
    ) -> ResultPage<()> {
        store::audit(
            tx,
            store::Decision {
                tenant: &admin.tenant.tenant_id,
                instance: &admin.instance,
                session: &self.session,
                direct: self.direct,
                issuer: &self.issuer,
                subject: &self.subject,
                id,
                action,
            },
        )
        .await
        .map_err(failure)
    }
}

fn same_person(first: &Claims, second: &Claims) -> bool {
    first.iss == second.iss
        && (first.sub == second.sub
            || first
                .oid
                .as_deref()
                .zip(second.oid.as_deref())
                .is_some_and(|(a, b)| {
                    !a.trim().is_empty() && a.trim().eq_ignore_ascii_case(b.trim())
                }))
}

#[derive(Serialize, Deserialize)]
struct Proposal {
    id: Uuid,
    tenant: String,
    person: Person,
    command: Command,
    version: Value,
    reason: String,
    expires: i64,
}

fn digest(value: &Value) -> ResultPage<String> {
    let mut canonical = value.clone();
    canonical.sort_all_objects();
    Ok(request_hash(
        &serde_json::to_vec(&canonical).map_err(|_| INVALID)?,
    ))
}

fn database<'a>(state: &'a AppState, admin: &AdminCtx) -> ResultPage<&'a PgPool> {
    if state
        .console
        .proxy
        .as_ref()
        .is_none_or(|p| p.mapping.approvals.is_empty())
    {
        return Err(StatusCode::NOT_FOUND);
    }
    Person::current(admin)?;
    state.pg_pool().ok_or(DENIED)
}

fn page(admin: &AdminCtx, body: &str) -> Response {
    super::inventory::private_token_page(render(admin, "approvals", "Two-person approval", body))
}

fn outcome(admin: &AdminCtx, status: &str, receipt: &Value, secret: Option<String>) -> Response {
    let mut body = format!(
        "<p>Request {}</p><pre>{}</pre>",
        esc(status),
        esc(&receipt.to_string())
    );
    if let Some(secret) = secret {
        body.push_str(&format!(
            "<p>Copy this credential now. It cannot be shown again.</p><pre>{}</pre>",
            esc(&secret)
        ));
    }
    page(admin, &body)
}

async fn queue(State(state): State<Arc<AppState>>, headers: HeaderMap) -> ResultPage<Response> {
    let admin = admin_auth(&state, &headers).await.map_err(|_| DENIED)?;
    let pool = database(&state, &admin)?;
    let rows = store::recent(pool, &admin.tenant.tenant_id)
        .await
        .map_err(failure)?;
    let mut body = format!(
        "<h2>Recent requests</h2>{}<ul>",
        super::inventory::newest(rows.len(), store::RECENT, "requests")
    );
    for row in rows {
        let proposal: Proposal = serde_json::from_value(row.request).map_err(|_| UNAVAILABLE)?;
        if !admin.custom_action_allowed(proposal.command.key()?) {
            continue;
        }
        let status = if !row.live && row.outcome == "pending" {
            "expired"
        } else {
            &row.outcome
        };
        body.push_str(&format!(
            r#"<li><a href="/admin/approvals/{}">{}</a> {} · {}</li>"#,
            row.id,
            proposal.command.key()?,
            esc(&proposal.person.subject),
            esc(status)
        ));
    }
    body.push_str("</ul>");
    if listed(&state, sign_in_settings::KEY) && admin.custom_action_allowed(sign_in_settings::KEY) {
        body.push_str(
            &sign_in_settings::page(&state, pool, &admin.tenant.tenant_id)
                .await
                .map_err(failure)?,
        );
    }
    if !admin.read_only() && admin.custom_action_allowed("approval.file") {
        let actions = ACTIONS
            .iter()
            .copied()
            .filter(|k| listed(&state, k) && admin.custom_action_allowed(k))
            .collect::<Vec<_>>()
            .join(", ");
        body.push_str(&format!(r#"<h2>Request a change</h2><p>Available actions: {}</p>
        <p>Enter the command as JSON using the console sign-on guide. Include no passwords or bearer tokens. A different operator must decide within ten minutes.</p>
        <form method="post" action="/admin/approvals">{}<label>Command <textarea required name="command" rows="8"></textarea></label>
        <label>Reason <textarea required maxlength="1000" name="reason"></textarea></label><button>File request</button></form>"#,esc(&actions),csrf_field(&admin)));
    }
    Ok(page(&admin, &body))
}

async fn read(pool: &PgPool, tenant: &str, id: Uuid) -> ResultPage<store::Request> {
    let mut db = pool.acquire().await.map_err(|_| UNAVAILABLE)?;
    store::get(&mut db, tenant, id).await.map_err(failure)
}

async fn detail(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> ResultPage<Response> {
    let admin = admin_auth(&state, &headers).await.map_err(|_| DENIED)?;
    let row = read(database(&state, &admin)?, &admin.tenant.tenant_id, id).await?;
    let proposal: Proposal = serde_json::from_value(row.request).map_err(|_| UNAVAILABLE)?;
    if !admin.custom_action_allowed(proposal.command.key()?) {
        return Err(DENIED);
    }
    if let Some(receipt) = row.receipt {
        return Ok(outcome(&admin, &row.outcome, &receipt, None));
    }
    let command = serde_json::to_string_pretty(&proposal.command).map_err(|_| UNAVAILABLE)?;
    let expiry = chrono::DateTime::from_timestamp(proposal.expires, 0).ok_or(UNAVAILABLE)?;
    // The change of sign-in settings is shown on its own lines below.
    let mut versions = proposal.version.clone();
    if let Some(fields) = versions.as_object_mut() {
        fields.remove("change");
    }
    let mut body=format!("<p>Requested by {} at issuer {}</p><p>Reason: {}</p><pre>{}</pre><p>Based on versions {}</p><p>Expires {}</p><p>Digest <code>{}</code></p>",
        esc(&proposal.person.subject), esc(&proposal.person.issuer),esc(&proposal.reason),esc(&command),esc(&versions.to_string()),expiry,esc(&row.digest));
    if let Some(change) = proposal.version["change"].as_array() {
        let lines = change
            .iter()
            .filter_map(Value::as_str)
            .map(esc)
            .collect::<Vec<_>>();
        body.push_str(&format!(
            "<h2>Change of the sign-in settings</h2><pre>{}</pre>",
            lines.join("\n")
        ));
    }
    if !row.live {
        body.push_str("<p>Expired</p>");
    } else if !admin.read_only() {
        body.push_str(&format!(r#"<form method="post" action="/admin/approvals/{id}">{}<input type="hidden" name="digest" value="{}">"#,csrf_field(&admin),esc(&row.digest)));
        if let Some(id) = proposal.command.rw_target() {
            body.push_str(&format!(r#"<label>To approve, type <code>{}</code> <input name="confirm" autocomplete="off"></label>
            <label>Same-tenant rw credential <input type="password" name="rw_token" autocomplete="off"></label>"#,esc(id)));
        }
        for decision in ["approve", "decline"] {
            if admin.custom_action_allowed(&format!("approval.{decision}")) {
                body.push_str(&format!(
                    r#"<button name="decision" value="{decision}">{decision}</button>"#
                ));
            }
        }
        body.push_str("</form>");
    }
    Ok(page(&admin, &body))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FileForm {
    _csrf: String,
    reason: String,
    command: String,
}

async fn file(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Form(form): Form<FileForm>,
) -> ResultPage<Response> {
    let admin = admin_auth(&state, &headers).await.map_err(|_| DENIED)?;
    let pool = database(&state, &admin)?;
    states::check_tier_a(&admin, &form._csrf).map_err(|_| DENIED)?;
    let reason = form.reason.trim().to_owned();
    if reason.is_empty() || reason.chars().count() > 1000 {
        return Err(INVALID);
    }
    let command: Command = serde_json::from_str(&form.command).map_err(|_| INVALID)?;
    let key = command.key()?;
    if !listed(&state, key)
        || !admin.custom_action_allowed("approval.file")
        || !admin.custom_action_allowed(key)
    {
        return Err(DENIED);
    }
    let mut person = Person::current(&admin)?;
    let tenant = &admin.tenant.tenant_id;
    let mut tx = pool.begin().await.map_err(|_| UNAVAILABLE)?;
    let version = command.version(&state, &mut tx, tenant).await?;
    let claims = person.claims(&state, &mut tx, tenant).await?;
    let map = &state.console.proxy.as_ref().ok_or(DENIED)?.mapping;
    let approved = sign_in_settings::approved(&state, &mut *tx)
        .await
        .map_err(failure)?;
    if !map
        .allows_approval(
            tenant,
            key,
            &[(&claims, "approval.file")],
            approved.as_deref(),
        )
        .await
    {
        return Err(DENIED);
    }
    person.oid = claims.oid;
    let id = Uuid::now_v7();
    let expires = chrono::Utc::now().timestamp() + 600;
    let proposal = Proposal {
        id,
        tenant: tenant.clone(),
        person,
        command,
        version,
        reason,
        expires,
    };
    let value = serde_json::to_value(&proposal).map_err(|_| INVALID)?;
    store::file(&mut tx, tenant, id, &value, &digest(&value)?, expires)
        .await
        .map_err(failure)?;
    proposal
        .person
        .record(&mut tx, &admin, id, "approval.file")
        .await?;
    tx.commit().await.map_err(|_| UNAVAILABLE)?;
    tracing::info!(approval_id=%id,action="approval.file","console decision");
    Ok(Redirect::to(&format!("/admin/approvals/{id}")).into_response())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DecisionForm {
    _csrf: String,
    digest: String,
    decision: String,
    #[serde(default)]
    rw_token: String,
    #[serde(default)]
    confirm: String,
}

async fn decide(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Form(form): Form<DecisionForm>,
) -> ResultPage<Response> {
    let admin = admin_auth(&state, &headers).await.map_err(|_| DENIED)?;
    let pool = database(&state, &admin)?;
    states::check_tier_a(&admin, &form._csrf).map_err(|_| DENIED)?;
    let (decision, status) = match form.decision.as_str() {
        "approve" => ("approval.approve", "approved"),
        "decline" => ("approval.decline", "declined"),
        _ => return Err(INVALID),
    };
    let person = Person::current(&admin)?;
    let tenant = &admin.tenant.tenant_id;
    let preview = read(pool, tenant, id).await?;
    if preview.digest != form.digest || digest(&preview.request)? != form.digest {
        return Err(STALE);
    }
    let proposal: Proposal = serde_json::from_value(preview.request).map_err(|_| UNAVAILABLE)?;
    let key = proposal.command.key()?;
    if proposal.tenant != *tenant
        || proposal.id != id
        || !listed(&state, key)
        || !admin.custom_action_allowed(decision)
        || !admin.custom_action_allowed(key)
    {
        return Err(DENIED);
    }
    if let Some(receipt) = preview.receipt {
        return Ok(outcome(&admin, &preview.outcome, &receipt, None));
    }
    if !preview.live {
        return Err(STALE);
    }
    // A second operator does not replace the separate data-plane authority.
    // Check it only on execution. Never include a credential in a proposal.
    if decision == "approval.approve" {
        if let Some(target) = proposal.command.rw_target() {
            if form.confirm.trim() != target || form.rw_token.trim().is_empty() {
                return Err(DENIED);
            }
            super::rw_credential(&state, &admin, &form.rw_token).map_err(|_| DENIED)?;
        }
    }
    // The fleet preflight needs pool connections. Recheck the generations
    // under lock below, without holding a connection during the preflight.
    let mut refused = None;
    if decision == "approval.approve" {
        if let Command::Promote {
            index_version_id, ..
        } = &proposal.command
        {
            let checked =
                crate::datastore_builds::check_promotion(&state, tenant, index_version_id, None);
            refused = checked.await.err();
        }
    }
    let mut tx = pool.begin().await.map_err(|_| UNAVAILABLE)?;
    let row = store::get(&mut tx, tenant, id).await.map_err(failure)?;
    if row.digest != form.digest || digest(&row.request)? != form.digest {
        return Err(STALE);
    }
    if let Some(receipt) = row.receipt {
        return Ok(outcome(&admin, &row.outcome, &receipt, None));
    }
    if !row.live {
        return Err(STALE);
    }
    if decision == "approval.approve"
        && proposal
            .command
            .version(&state, &mut tx, tenant)
            .await
            .map_err(|e| if e == INVALID { STALE } else { e })?
            != proposal.version
    {
        return Err(STALE);
    }
    // Lock both sessions in a stable order even when the same two
    // operators are deciding one another's requests concurrently.
    let (first, second) = if proposal.person.session <= person.session {
        (
            proposal.person.claims(&state, &mut tx, tenant).await?,
            person.claims(&state, &mut tx, tenant).await?,
        )
    } else {
        let second = person.claims(&state, &mut tx, tenant).await?;
        (
            proposal.person.claims(&state, &mut tx, tenant).await?,
            second,
        )
    };
    let map = &state.console.proxy.as_ref().ok_or(DENIED)?.mapping;
    let approved = sign_in_settings::approved(&state, &mut *tx)
        .await
        .map_err(failure)?;
    if first.oid != proposal.person.oid
        || same_person(&first, &second)
        || !map
            .allows_approval(
                tenant,
                key,
                &[(&first, "approval.file"), (&second, decision)],
                approved.as_deref(),
            )
            .await
    {
        return Err(DENIED);
    }
    // The caller is now known to be one who may promote. The check is made
    // again for them, which has an artifact that is not open opened.
    if let Some(refusal) = refused {
        drop(tx);
        if let Command::Promote {
            index_version_id,
            expected_staged_generation,
            expected_serving_generation,
        } = &proposal.command
        {
            let expected = (*expected_staged_generation, *expected_serving_generation);
            crate::datastore_builds::check_promotion(
                &state,
                tenant,
                index_version_id,
                Some(expected),
            )
            .await
            .map_err(failure)?;
        }
        return Err(failure(refusal));
    }
    let (receipt, secret) = if decision == "approval.approve" {
        // Application operation IDs are scoped to the principal. Keep
        // that scope stable when the same person files the command again.
        let actor = if matches!(proposal.command, Command::Application { .. }) {
            format!("console/{}", digest(&json!([first.iss, first.sub]))?)
        } else {
            format!("approval/{id}")
        };
        let by = By {
            id,
            actor,
            people: format!("{} and {}", first.sub, second.sub),
            reason: proposal.reason,
        };
        proposal
            .command
            .execute(&state, &mut tx, tenant, &by)
            .await?
    } else {
        (json!({"id":id}), None)
    };
    if !store::finish(&mut tx, tenant, id, status, &receipt)
        .await
        .map_err(failure)?
    {
        return Err(STALE);
    }
    person.record(&mut tx, &admin, id, decision).await?;
    tx.commit().await.map_err(|_| UNAVAILABLE)?;
    tracing::info!(approval_id=%id,action=decision,"console decision");
    Ok(outcome(&admin, status, &receipt, secret))
}

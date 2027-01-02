// SPDX-License-Identifier: Apache-2.0
//! Management reads (1.6.0): reports, the job list and the effective
//! configuration, for Server's unified console and for `mxctl`.
//!
//! Every route here is a read, needs the `mgmt` role and answers for the
//! caller's tenant only. The tenant comes from the authenticated caller and
//! is never a parameter. The routes live on the `control` role beside the
//! registry and are mounted by one merge line in [`crate::rest::router`].
//!
//! A read that succeeds is not journaled: it changes nothing. A read refused
//! by the role check is, as every route's `403` is from 1.6.0: the check goes
//! through [`crate::rest::checked`] under the read's own kind.

use crate::config::{AuthMode, Role};
use crate::rest::{auth, checked, op_record, request_id, ApiError};
use crate::state::{AppState, Caller};
use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::routing::get;
use axum::{Json, Router};
use munarium_matrix_core::Refusal;
use munarium_matrix_types::dto::*;
use serde::Deserialize;
use std::collections::BTreeMap;
use std::sync::Arc;

type Result<T> = std::result::Result<T, ApiError>;

/// `/version` capability names. Each names one management feature a client
/// may rely on.
pub const CAP_OPERATOR_IDENTITY: &str = "operator-identity";
pub const CAP_AUTHOR_SEED: &str = "author-seed";
pub const CAP_REPORTS: &str = "reports";
pub const CAP_JOBS: &str = "jobs";
pub const CAP_CONFIG_EFFECTIVE: &str = "config-effective";
/// Refusals are journaled (M-02): `GET /v1/journal?refusals=true` returns
/// them, and jobs carry `error_code` and `error_message`.
pub const CAP_JOURNAL_REFUSALS: &str = "journal-refusals";
pub const CAP_JOURNAL_FILTERS: &str = "journal-filters";
pub const CAP_CONDITIONAL_DECISIONS: &str = "conditional-decisions";
pub const CAP_EXPECTED_TENANT: &str = "expected-tenant";
pub const CAP_DECISION_ID_CORRELATION: &str = "decision-id-correlation";
pub const CAP_QUERY_DOCUMENT_RUNS: &str = "query-document-runs";

/// The capabilities this process serves.
///
/// `/v1/whoami` is on every role. The management reads and the journal are
/// mounted only on a role that serves the control plane, so a `query`
/// container does not advertise routes it would answer 404 on.
pub fn capabilities(role: Role) -> Vec<String> {
    let mut caps = vec![CAP_OPERATOR_IDENTITY, CAP_EXPECTED_TENANT];
    if role.serves_control() || role.serves_query() {
        caps.push(CAP_DECISION_ID_CORRELATION);
    }
    if role.serves_control() {
        caps.extend([
            CAP_AUTHOR_SEED,
            CAP_CONDITIONAL_DECISIONS,
            CAP_CONFIG_EFFECTIVE,
            CAP_JOBS,
            CAP_JOURNAL_FILTERS,
            CAP_JOURNAL_REFUSALS,
            CAP_QUERY_DOCUMENT_RUNS,
            CAP_REPORTS,
        ]);
    }
    caps.sort_unstable();
    caps.into_iter().map(String::from).collect()
}

/// The management routes. Merged only where the control plane is served.
pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/v1/reports/queues", get(report_queues))
        .route("/v1/reports/activity", get(report_activity))
        .route("/v1/reports/refusals", get(report_refusals))
        .route("/v1/reports/budgets", get(report_budgets))
        .route("/v1/reports/sync-runs", get(report_sync_runs))
        .route("/v1/reports/checkpoints", get(report_checkpoints))
        .route("/v1/reports/verifications", get(report_verifications))
        .route("/v1/reports/drift", get(report_drift))
        .route("/v1/jobs", get(list_jobs))
        .route("/v1/jobs/{id}", get(get_job))
        .route("/v1/config/effective", get(effective_config))
}

/// Authenticate and require `mgmt`. A 401 or 403 is decided here, before
/// any store read. A 403 is journaled under the caller's tenant as `kind`,
/// with the code `forbidden`; a 401 is counted, not journaled.
async fn manager(state: &AppState, headers: &HeaderMap, kind: &str) -> Result<Caller> {
    let caller = auth(state, headers).await?;
    let rec = op_record(kind, request_id(headers), "api");
    checked(state, &caller, caller.require_mgmt(), rec).await?;
    Ok(caller)
}

pub(crate) fn bad_parameter(message: impl Into<String>) -> ApiError {
    ApiError::from(Refusal::invalid(
        "management_parameter_invalid",
        message.into(),
    ))
}

/// A query parameter that is absent or empty is `None`: a cleared form field
/// must not change the answer.
pub(crate) fn present(value: &Option<String>) -> Option<&str> {
    value.as_deref().map(str::trim).filter(|v| !v.is_empty())
}

/// A name filter: a source, mapping or asset name, possibly `name@version`.
fn name_filter(param: &str, value: &Option<String>) -> Result<Option<String>> {
    let Some(v) = present(value) else {
        return Ok(None);
    };
    let ok = v.len() <= 200
        && v.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '@'));
    if !ok {
        return Err(bad_parameter(format!(
            "{param} must be at most 200 letters, digits, '-', '_', '.' or '@'"
        )));
    }
    Ok(Some(v.to_string()))
}

fn one_of(param: &str, value: &Option<String>, allowed: &[&str]) -> Result<Option<String>> {
    let Some(v) = present(value) else {
        return Ok(None);
    };
    if allowed.contains(&v) {
        Ok(Some(v.to_string()))
    } else {
        Err(bad_parameter(format!(
            "{param} must be one of {}",
            allowed.join(", ")
        )))
    }
}

pub(crate) fn integer(
    param: &str,
    value: &Option<String>,
    default: i64,
    min: i64,
    max: i64,
) -> Result<i64> {
    let Some(v) = present(value) else {
        return Ok(default);
    };
    match v.parse::<i64>() {
        Ok(n) if (min..=max).contains(&n) => Ok(n),
        _ => Err(bad_parameter(format!(
            "{param} must be an integer from {min} to {max}"
        ))),
    }
}

// ---------------------------------------------------------------------------
// reports
// ---------------------------------------------------------------------------

#[derive(Debug, Default, Deserialize)]
struct WindowParams {
    hours: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct SourceParams {
    source: Option<String>,
    limit: Option<String>,
}

async fn report_queues(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Json<QueueReport>> {
    let caller = manager(&state, &headers, "read_report_queues").await?;
    let rows = state.store.queue_depth(&caller.tenant).await?;
    Ok(Json(QueueReport {
        queues: rows
            .into_iter()
            .map(|r| QueueDepthRow {
                queue: r.queue,
                state: r.state,
                count: r.count,
                oldest_age_seconds: r.oldest_age_seconds,
            })
            .collect(),
    }))
}

async fn report_activity(
    State(state): State<Arc<AppState>>,
    Query(p): Query<WindowParams>,
    headers: HeaderMap,
) -> Result<Json<ActivityReport>> {
    let caller = manager(&state, &headers, "read_report_activity").await?;
    let hours = integer("hours", &p.hours, 24, 1, 720)?;
    let rows = state.store.activity(&caller.tenant, hours).await?;
    Ok(Json(ActivityReport {
        hours,
        kinds: rows
            .into_iter()
            .map(|(kind, total, refused)| ActivityRow {
                kind,
                total,
                refused,
            })
            .collect(),
    }))
}

async fn report_refusals(
    State(state): State<Arc<AppState>>,
    Query(p): Query<WindowParams>,
    headers: HeaderMap,
) -> Result<Json<RefusalReport>> {
    let caller = manager(&state, &headers, "read_report_refusals").await?;
    let hours = integer("hours", &p.hours, 24, 1, 720)?;
    let rows = state.store.refusal_counts(&caller.tenant, hours).await?;
    Ok(Json(RefusalReport {
        hours,
        refusals: rows
            .into_iter()
            .map(|r| RefusalCountRow {
                code: r.code,
                kind: r.kind,
                count: r.count,
            })
            .collect(),
    }))
}

async fn report_budgets(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Json<BudgetReport>> {
    let caller = manager(&state, &headers, "read_report_budgets").await?;
    let rows = state.store.budget_ledger(&caller.tenant).await?;
    Ok(Json(BudgetReport {
        sources: rows
            .into_iter()
            .map(|r| BudgetLedgerRow {
                source: r.source_name,
                held: r.held,
                settled: r.settled,
                released: r.released,
            })
            .collect(),
    }))
}

async fn report_sync_runs(
    State(state): State<Arc<AppState>>,
    Query(p): Query<SourceParams>,
    headers: HeaderMap,
) -> Result<Json<SyncRunsReport>> {
    let caller = manager(&state, &headers, "read_report_sync_runs").await?;
    let source = name_filter("source", &p.source)?;
    let limit = integer("limit", &p.limit, 50, 1, 200)?;
    let rows = state
        .store
        .list_sync_runs(&caller.tenant, source.as_deref(), limit)
        .await?;
    Ok(Json(SyncRunsReport {
        runs: rows
            .into_iter()
            .map(|r| SyncRunRow {
                id: r.id,
                source: r.source_name,
                entity: r.entity,
                state: r.state,
                mode: r.mode,
                records_read: r.records_read,
                records_rendered: r.records_rendered,
                records_excluded: r.records_excluded,
                documents_uploaded: r.documents_uploaded,
                documents_skipped: r.documents_skipped,
                watermark: r.watermark,
                refusal: r.refusal,
                started_at: r.started_at,
                ended_at: r.ended_at,
            })
            .collect(),
    }))
}

async fn report_checkpoints(
    State(state): State<Arc<AppState>>,
    Query(p): Query<SourceParams>,
    headers: HeaderMap,
) -> Result<Json<CheckpointsReport>> {
    let caller = manager(&state, &headers, "read_report_checkpoints").await?;
    let source = name_filter("source", &p.source)?;
    let rows = state
        .store
        .list_checkpoints(&caller.tenant, source.as_deref())
        .await?;
    Ok(Json(CheckpointsReport {
        checkpoints: rows
            .into_iter()
            .map(|r| CheckpointRow {
                source: r.source_name,
                entity: r.entity,
                version: r.version,
                watermark: r.watermark,
                event_position: r.event_position,
                schema_fingerprint: r.schema_fingerprint,
                updated_at: r.updated_at,
            })
            .collect(),
    }))
}

async fn report_verifications(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Json<VerificationsReport>> {
    let caller = manager(&state, &headers, "read_report_verifications").await?;
    let rows = state.store.latest_verifications(&caller.tenant).await?;
    Ok(Json(VerificationsReport {
        verifications: rows
            .into_iter()
            .map(
                |(kind, name, fingerprint, passed, failed, verified_at)| VerificationRow {
                    kind,
                    name,
                    fingerprint,
                    passed,
                    failed,
                    verified_at,
                },
            )
            .collect(),
    }))
}

async fn report_drift(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Json<DriftReport>> {
    let caller = manager(&state, &headers, "read_report_drift").await?;
    let rows = state.store.drifted_assets(&caller.tenant).await?;
    Ok(Json(DriftReport {
        assets: rows
            .into_iter()
            .map(|r| DriftedAssetRow {
                kind: r.kind,
                asset_ref: r.asset_ref,
                request_id: r.request_id,
                decision_id: r.decision_id,
                applied_at: r.applied_at,
            })
            .collect(),
    }))
}

// ---------------------------------------------------------------------------
// jobs
// ---------------------------------------------------------------------------

const QUEUES: &[&str] = &["sync", "reconcile"];
const JOB_KINDS: &[&str] = &["sync", "document", "query-document", "mapping"];
const JOB_STATES: &[&str] = &["queued", "running", "done", "failed", "refused"];

#[derive(Debug, Default, Deserialize)]
struct JobParams {
    queue: Option<String>,
    kind: Option<String>,
    state: Option<String>,
    source: Option<String>,
    cursor: Option<String>,
    limit: Option<String>,
}

/// The keyset cursor, `<created_us>.<id>`: opaque to a client, which passes
/// back what `next_cursor` gave it.
pub(crate) fn encode_cursor(created_us: i64, id: &str) -> String {
    format!("{created_us}.{id}")
}

pub(crate) fn decode_cursor(value: &Option<String>) -> Result<Option<(i64, String)>> {
    let Some(v) = present(value) else {
        return Ok(None);
    };
    let invalid =
        || bad_parameter("cursor is not one this server issued; start from the first page");
    let (us, id) = v.split_once('.').ok_or_else(invalid)?;
    let us: i64 = us.parse().map_err(|_| invalid())?;
    let id_ok = !id.is_empty()
        && id.len() <= 64
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'));
    if !id_ok {
        return Err(invalid());
    }
    Ok(Some((us, id.to_string())))
}

fn job_dto(r: munarium_matrix_store::reports::JobRow) -> JobRow {
    JobRow {
        id: r.id,
        queue: r.queue,
        kind: r.kind,
        target: r.target,
        entity: r.entity,
        state: r.state,
        attempts: r.attempts,
        claimed_by: r.claimed_by,
        run_id: r.run_id,
        error_code: r.error_code,
        error_message: r.error_message,
        created_at: r.created_at,
        updated_at: r.updated_at,
        scheduled_at: r.scheduled_at,
        age_seconds: r.age_seconds,
    }
}

async fn list_jobs(
    State(state): State<Arc<AppState>>,
    Query(p): Query<JobParams>,
    headers: HeaderMap,
) -> Result<Json<JobListResponse>> {
    let caller = manager(&state, &headers, "read_jobs").await?;
    let limit = integer(
        "limit",
        &p.limit,
        50,
        1,
        munarium_matrix_store::reports::JOB_PAGE_MAX,
    )?;
    let q = munarium_matrix_store::reports::JobQuery {
        queue: one_of("queue", &p.queue, QUEUES)?,
        kind: one_of("kind", &p.kind, JOB_KINDS)?,
        state: one_of("state", &p.state, JOB_STATES)?,
        source: name_filter("source", &p.source)?,
        before: decode_cursor(&p.cursor)?,
        // One more than the page, so a full page knows whether another exists.
        limit: limit + 1,
    };
    let mut rows = state.store.list_jobs(&caller.tenant, &q).await?;
    let next_cursor = if rows.len() as i64 > limit {
        rows.truncate(limit as usize);
        rows.last().map(|r| encode_cursor(r.created_us, &r.id))
    } else {
        None
    };
    Ok(Json(JobListResponse {
        jobs: rows.into_iter().map(job_dto).collect(),
        next_cursor,
    }))
}

async fn get_job(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<Json<JobRow>> {
    let caller = manager(&state, &headers, "read_job").await?;
    // Another tenant's job and a job that does not exist get the same 404.
    let not_found = || {
        ApiError::from(Problem::new(
            "not-found",
            404,
            "not found",
            "job not found".to_string(),
        ))
    };
    if id.len() > 64 || !id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
        return Err(not_found());
    }
    match state.store.get_job(&caller.tenant, &id).await? {
        Some(row) => Ok(Json(job_dto(row))),
        None => Err(not_found()),
    }
}

// ---------------------------------------------------------------------------
// effective configuration
// ---------------------------------------------------------------------------

const PREFIX: &str = "MUNARIUM_MATRIX_";

/// Whether a `MUNARIUM_MATRIX_` variable is set to a non-empty value, the
/// same test `config.rs` applies when it reads one.
fn is_set(name: &str) -> bool {
    std::env::var_os(format!("{PREFIX}{name}")).is_some_and(|v| !v.is_empty())
}

fn source_of(name: &str) -> String {
    if is_set(name)
        || (matches!(name, "LOG" | "LOG_FORMAT")
            && std::env::var_os(format!("MUNARIUM_{name}")).is_some())
    {
        "environment"
    } else {
        "default"
    }
    .to_string()
}

fn deploy(name: &str, value: impl Into<Option<String>>, default: Option<&str>) -> EffectiveSetting {
    EffectiveSetting {
        name: name.to_string(),
        value: value.into(),
        default: default.map(String::from),
        source: source_of(name),
        class: "deploy".into(),
        detail: None,
    }
}

fn secret(name: &str, present: bool, detail: Option<String>) -> EffectiveSetting {
    EffectiveSetting {
        name: name.to_string(),
        value: Some(if present { "present" } else { "absent" }.into()),
        default: None,
        source: source_of(name),
        class: "secret".into(),
        detail,
    }
}

fn file(name: &str, startup: Option<(&str, bool)>) -> EffectiveSetting {
    let (path, readable) = startup.map_or((None, false), |(path, readable)| (Some(path), readable));
    EffectiveSetting {
        name: name.to_string(),
        value: path.map(String::from),
        default: None,
        source: if path.is_some() {
            "environment"
        } else {
            "default"
        }
        .into(),
        class: "file".into(),
        detail: Some(if readable { "present" } else { "absent" }.into()),
    }
}

fn env_value(name: &str) -> Option<String> {
    std::env::var(format!("{PREFIX}{name}"))
        .ok()
        .filter(|v| !v.trim().is_empty())
}

/// A URL with any user information removed, so `https://user:pass@host`
/// cannot reach the response. `None` when the value does not parse as a URL;
/// the caller then reports only that a value is set.
fn url_without_credentials(raw: &str) -> Option<(String, bool)> {
    let raw = raw.trim();
    let (scheme, rest) = raw.split_once("://")?;
    let scheme_ok = !scheme.is_empty()
        && scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'));
    if !scheme_ok || rest.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return None;
    }
    // A query string or fragment may carry a key: neither is kept.
    let end = rest.find(['?', '#']).unwrap_or(rest.len());
    let mut stripped = end < rest.len();
    let rest = &rest[..end];
    let (authority, path) = match rest.find('/') {
        Some(i) => rest.split_at(i),
        None => (rest, ""),
    };
    let host = match authority.rfind('@') {
        Some(i) => {
            stripped = true;
            &authority[i + 1..]
        }
        None => authority,
    };
    if host.is_empty() {
        return None;
    }
    Some((format!("{scheme}://{host}{path}"), stripped))
}

fn url_setting(name: &str, raw: Option<&str>) -> EffectiveSetting {
    let mut s = deploy(name, None, None);
    if let Some(raw) = raw {
        match url_without_credentials(raw) {
            Some((clean, stripped)) => {
                s.value = Some(clean);
                if stripped {
                    s.detail = Some("credentials or a query string were removed".into());
                }
            }
            None => {
                s.value = Some("present".into());
                s.detail = Some("not shown: the value does not parse as a URL".into());
            }
        }
    }
    s
}

/// How a secret reference is shown: `env:NAME`, `file:PATH`, or a bare
/// `NAME` for `MUNARIUM_MATRIX_SECRET_<NAME>`. A value in any other form is
/// not shown, because it may be a secret pasted where a reference belongs.
///
/// The name rule is the asset validator's reference rule with its
/// literal-secret rule folded in: at most 40 characters, because the
/// validator reads anything longer as an opaque token, and none of the
/// token prefixes it refuses.
fn shown_reference(reference: &str) -> Option<String> {
    let r = reference.trim();
    let name_ok = |n: &str| {
        !n.is_empty()
            && n.len() <= 40
            && n.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
            && !["eyJ", "sk-", "dapi", "xoxb-"]
                .iter()
                .any(|p| n.starts_with(p))
    };
    if let Some(path) = r.strip_prefix("file:") {
        let ok = !path.is_empty()
            && path.len() <= 512
            && !path
                .chars()
                .any(|c| c.is_control() || c.is_whitespace() || matches!(c, '=' | '?' | '#'));
        return ok.then(|| r.to_string());
    }
    name_ok(r.strip_prefix("env:").unwrap_or(r)).then(|| r.to_string())
}

/// `SERVER_TOKEN_REF` is not validated the way an asset is, so a bare value
/// is shown only when it resolves: a token pasted in place of a name does
/// not name a `MUNARIUM_MATRIX_SECRET_` variable and stays hidden.
fn shown_config_reference(reference: &str, resolved: bool) -> Option<String> {
    let r = reference.trim();
    let prefixed = r.starts_with("env:") || r.starts_with("file:");
    shown_reference(r).filter(|_| prefixed || resolved)
}

fn resolves(reference: &str) -> bool {
    // The value is dropped here and never leaves this function.
    crate::config::resolve_secret(reference).is_ok()
}

/// The secret references in one applied asset.
fn asset_references(yaml: &str) -> Vec<String> {
    use munarium_matrix_types::Asset;
    let mut refs = Vec::new();
    match munarium_matrix_types::parse_asset(yaml) {
        Ok(Asset::DataSource(ds)) => {
            refs.extend(ds.spec.credential_ref.clone());
            for class in &ds.spec.authorization.classes {
                refs.extend(class.credential_ref.clone());
            }
        }
        Ok(Asset::DocumentSource(ds)) => {
            refs.extend(ds.spec.connection.credential_refs.values().cloned());
            refs.extend(
                ds.spec
                    .server_targets
                    .values()
                    .map(|t| t.credential_ref.clone()),
            );
        }
        // No credential field in these kinds. A query document reaches a
        // source only through its sections' query contracts, whose data
        // sources are listed above. Named one by one so a new kind must be
        // classified here before it compiles.
        Ok(Asset::QueryDocument(_))
        | Ok(Asset::QueryContract(_))
        | Ok(Asset::ClaimMapping(_))
        | Ok(Asset::MetricView(_))
        | Ok(Asset::DataView(_))
        | Err(_) => {}
    }
    refs
}

/// Ambient cloud credential variables the adapters and connectors read.
const AMBIENT: &[(&str, &str, &[&str])] = &[
    (
        "aws",
        "AWS_ACCESS_KEY_ID",
        &["landing", "dynamodb", "objstore"],
    ),
    (
        "aws",
        "AWS_SECRET_ACCESS_KEY",
        &["landing", "dynamodb", "objstore"],
    ),
    (
        "aws",
        "AWS_SESSION_TOKEN",
        &["landing", "dynamodb", "objstore"],
    ),
    ("aws", "AWS_ROLE_ARN", &["landing", "dynamodb", "objstore"]),
    (
        "aws",
        "AWS_WEB_IDENTITY_TOKEN_FILE",
        &["landing", "dynamodb", "objstore"],
    ),
    (
        "aws",
        "AWS_CONTAINER_CREDENTIALS_RELATIVE_URI",
        &["landing", "dynamodb", "objstore"],
    ),
    (
        "aws",
        "AWS_CONTAINER_CREDENTIALS_FULL_URI",
        &["landing", "dynamodb", "objstore"],
    ),
    (
        "azure",
        "AZURE_CLIENT_ID",
        &["landing", "cosmos", "objstore"],
    ),
    (
        "azure",
        "AZURE_TENANT_ID",
        &["landing", "cosmos", "objstore"],
    ),
    (
        "azure",
        "AZURE_FEDERATED_TOKEN_FILE",
        &["landing", "cosmos", "objstore"],
    ),
    (
        "azure",
        "IDENTITY_ENDPOINT",
        &["landing", "cosmos", "objstore"],
    ),
];

/// Settings that are test hooks: reported as a warning when set, never as a
/// setting.
const TEST_HOOKS: &[&str] = &["DYNAMODB_LOCAL", "TEST_PAUSE_MS"];

async fn effective_config(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Json<EffectiveConfigResponse>> {
    let caller = manager(&state, &headers, "read_effective_config").await?;
    let cfg = &state.config;
    let mut settings = Vec::new();

    settings.push(deploy("ROLE", Some(cfg.role.as_str().into()), Some("all")));
    let (mode, tokens) = match &cfg.auth {
        AuthMode::Disabled => ("disabled", None),
        AuthMode::Static(t) => ("static", Some(t)),
    };
    settings.push(deploy("AUTH_MODE", Some(mode.into()), Some("static")));
    // Static tokens: whether they are set, and how many this tenant holds by
    // role. Another tenant's tokens are not counted: their existence is that
    // tenant's business.
    let detail = tokens.map(|t| {
        let mut by_role: BTreeMap<&str, usize> = BTreeMap::new();
        for tok in t.iter().filter(|t| t.tenant == caller.tenant) {
            *by_role.entry(tok.role.as_str()).or_default() += 1;
        }
        if by_role.is_empty() {
            "no tokens for this tenant".to_string()
        } else {
            let parts: Vec<String> = by_role.iter().map(|(r, n)| format!("{r} {n}")).collect();
            format!("this tenant: {}", parts.join(", "))
        }
    });
    settings.push(secret("STATIC_TOKENS", is_set("STATIC_TOKENS"), detail));
    settings.push(file(
        "STATIC_TOKEN_FILE",
        cfg.static_token_file
            .as_ref()
            .map(|f| (f.path.as_str(), f.readable)),
    ));

    let op = cfg.operator.as_ref();
    settings.push(deploy(
        "OPERATOR_AUTH",
        Some(if op.is_some() { "oidc" } else { "disabled" }.into()),
        Some("disabled"),
    ));
    settings.push(url_setting(
        "OPERATOR_ISSUER",
        op.map(|o| o.issuer.as_str()),
    ));
    settings.push(deploy(
        "OPERATOR_AUDIENCE",
        op.map(|o| o.audience.clone()),
        None,
    ));
    settings.push(url_setting(
        "OPERATOR_JWKS_URL",
        op.and_then(|o| o.jwks_url.as_deref()),
    ));
    // Config retains these paths only after loading their files successfully.
    settings.push(file(
        "OPERATOR_MAP_FILE",
        op.map(|o| (o.map_file.as_str(), true)),
    ));

    settings.push(secret("DATABASE_URL", cfg.database_url.is_some(), None));
    settings.push(deploy(
        "DB_MAX_CONNS",
        Some(cfg.db_max_conns.to_string()),
        Some("10"),
    ));
    settings.push(deploy(
        "MAX_CONCURRENCY",
        Some(cfg.max_concurrency.to_string()),
        Some("64"),
    ));
    settings.push(deploy(
        "HTTP_ADDR",
        Some(cfg.http_addr.clone()),
        Some("0.0.0.0:8180"),
    ));
    settings.push(deploy(
        "OPS_ADDR",
        Some(cfg.ops_addr.clone()),
        Some("0.0.0.0:9190"),
    ));
    settings.push(deploy(
        "GRPC_ADDR",
        Some(cfg.grpc_addr.clone().unwrap_or_else(|| "disabled".into())),
        Some("0.0.0.0:50151"),
    ));

    // Config retains the transport paths after loading the files at startup.
    let (tls_mode, cert_file, key_file) = match &cfg.transport.listener {
        crate::tls::ListenerTls::Disabled => ("disabled", None, None),
        crate::tls::ListenerTls::Enabled(c) => (
            "enabled",
            Some((c.cert_file.as_str(), true)),
            Some((c.key_file.as_str(), true)),
        ),
    };
    settings.push(deploy("TLS", Some(tls_mode.into()), Some("enabled")));
    settings.push(file("TLS_CERT_FILE", cert_file));
    settings.push(file("TLS_KEY_FILE", key_file));
    settings.push(deploy(
        "OUTBOUND_TLS",
        Some(cfg.transport.outbound.policy().as_str().into()),
        Some("required"),
    ));
    settings.push(file(
        "CA_BUNDLE_FILE",
        cfg.transport.outbound.ca_bundle_file().map(|p| (p, true)),
    ));

    settings.push(url_setting("SERVER_URL", cfg.server_url.as_deref()));
    settings.push(deploy(
        "TARGET_SERVER_VERSION",
        Some(cfg.target_server_version.clone()),
        None,
    ));
    let mut token_ref = secret("SERVER_TOKEN_REF", cfg.server_token_ref.is_some(), None);
    if let Some(r) = cfg.server_token_ref.as_deref() {
        let ok = resolves(r);
        let resolved = if ok { "resolves" } else { "does not resolve" };
        token_ref.detail = Some(match shown_config_reference(r, ok) {
            Some(shown) => format!("reference {shown}; {resolved}"),
            None => format!("reference not shown: not a recognised form; {resolved}"),
        });
    }
    settings.push(token_ref);

    settings.push(deploy(
        "PROMOTION_MIN_IDENTITY_PRECISION",
        Some(cfg.promotion_min_identity_precision.to_string()),
        Some("0.95"),
    ));
    settings.push(deploy(
        "PROMOTION_MIN_VALUE_CONFORMANCE",
        Some(cfg.promotion_min_value_conformance.to_string()),
        Some("0.99"),
    ));
    settings.push(deploy(
        "EGRESS_DEFAULT_DENY",
        Some(cfg.egress_default_deny.to_string()),
        Some("true"),
    ));
    settings.push(deploy(
        "LOG",
        Some(crate::logging::filter_setting()),
        Some("info"),
    ));
    settings.push(deploy(
        "LOG_FORMAT",
        Some(if cfg.log_format_json { "json" } else { "plain" }.into()),
        Some("plain"),
    ));
    settings.push(deploy("INSTANCE_ID", Some(cfg.instance_id.clone()), None));
    settings.push(deploy("FILE_ROOT", cfg.file_root.clone(), None));
    settings.push(deploy("FOLDER_ROOT", cfg.folder_root.clone(), None));
    settings.push(deploy(
        "JOB_LEASE_SECS",
        Some(
            env_value("JOB_LEASE_SECS")
                .and_then(|v| v.parse::<i64>().ok())
                .filter(|s| *s > 0)
                .unwrap_or(300)
                .to_string(),
        ),
        Some("300"),
    ));

    let mut warnings: Vec<String> = TEST_HOOKS
        .iter()
        .filter(|h| is_set(h))
        .map(|h| format!("{PREFIX}{h} is set: it is a test hook and does not belong in production"))
        .collect();
    warnings.extend(
        cfg.transport
            .opt_out_warnings()
            .into_iter()
            .map(String::from),
    );

    // Secret references named by this tenant's applied assets. A store
    // failure leaves the settings above complete and says so here.
    let (secret_references, secret_references_unavailable) =
        match state.store.list_assets(&caller.tenant, None, true).await {
            Ok(assets) => {
                let mut by_ref: BTreeMap<String, Vec<String>> = BTreeMap::new();
                let mut hidden = 0usize;
                for a in &assets {
                    for r in asset_references(&a.yaml) {
                        match shown_reference(&r) {
                            Some(_) => by_ref.entry(r).or_default().push(format!(
                                "{}/{}",
                                a.kind,
                                a.asset_ref()
                            )),
                            None => hidden += 1,
                        }
                    }
                }
                let mut out: Vec<SecretReferenceStatus> = by_ref
                    .into_iter()
                    .map(|(reference, mut assets)| {
                        assets.sort();
                        assets.dedup();
                        SecretReferenceStatus {
                            resolves: resolves(&reference),
                            reference,
                            assets,
                        }
                    })
                    .collect();
                out.sort_by(|a, b| a.reference.cmp(&b.reference));
                let note = (hidden > 0).then(|| {
                    format!("{hidden} reference(s) not shown: not a recognised reference form")
                });
                (out, note)
            }
            Err(_) => (
                Vec::new(),
                Some("the applied assets could not be read from the store".into()),
            ),
        };

    let ambient_credentials = AMBIENT
        .iter()
        .map(|(provider, variable, used_by)| AmbientCredential {
            provider: provider.to_string(),
            variable: variable.to_string(),
            present: std::env::var_os(variable).is_some_and(|v| !v.is_empty()),
            used_by: used_by.iter().map(|s| s.to_string()).collect(),
        })
        .collect();

    Ok(Json(EffectiveConfigResponse {
        settings,
        secret_references,
        secret_references_unavailable,
        ambient_credentials,
        warnings,
    }))
}

#[cfg(test)]
#[path = "management_tests.rs"]
mod tests;

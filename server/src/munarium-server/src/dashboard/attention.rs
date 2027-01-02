// SPDX-License-Identifier: Apache-2.0
//! Needs attention (`/admin/attention`): every condition an operator should
//! act on, across products.
use super::{
    admin_auth,
    inventory::urlencode,
    monitoring::{attention_checks, attention_strip, Check},
    render, AdminCtx, Tone,
};
use crate::charts::tile;
use crate::inference::{
    inference_status_for_config,
    report::{op_inference_report, InferenceReportQuery},
    LoadedConfig,
};
use crate::matrix_mgmt::{self, dto, Client};
use crate::reports_api;
use crate::state::AppState;
use axum::extract::State;
use axum::http::HeaderMap;
use axum::response::Response;
use axum::routing::get;
use axum::Router;
use chrono::{DateTime, TimeDelta, Utc};
use munarium_store_pg::inference as store;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

const BUDGET: Duration = Duration::from_secs(2);
const MATRIX: &str = "/admin/matrix";
const MATRIX_SETTINGS: &str = "/admin/settings?product=matrix";
const SERVER_SETTINGS: &str = "/admin/settings";
const INFERENCE: &str = "/admin/inference";
const REGISTRY: &str = "/admin/matrix/registry";
const WITHDRAWN: &str = "/admin/reviews?kind=certification";
const OFFLINE: &str = "The read did not finish within 2 s.";

/// This module's console routes, merged into the console router.
pub(super) fn routes() -> Router<Arc<AppState>> {
    Router::new().route("/admin/attention", get(page))
}

pub(super) async fn page(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let admin = match admin_auth(&state, &headers).await {
        Ok(admin) => admin,
        Err(response) => return response,
    };
    let tenant = &admin.tenant.tenant_id;
    let local_checks = async {
        let (counts, providers) = tokio::join!(
            reports_api::op_control_plane_counts(&state, tenant),
            crate::providers_api::op_list_providers(&state.providers, tenant),
        );
        attention_checks(&state, tenant, &counts, &providers).await
    };
    let (mut checks, (_, product_checks)) = tokio::join!(local_checks, products(&state, &admin));
    checks.extend(product_checks);
    render(
        &admin,
        "needs attention",
        "Needs attention",
        &attention_strip(&checks, false),
    )
}

pub(super) async fn products(state: &Arc<AppState>, admin: &AdminCtx) -> (String, Vec<Check>) {
    let (
        (matrix_tile, matrix_checks),
        (inference_tile, inference_checks, plain_endpoints),
        collections,
        withdrawn,
    ) = tokio::join!(
        matrix(state, admin),
        inference(state, admin),
        reports_api::op_collection_ops(state, &admin.tenant.tenant_id, None),
        withdrawn_answers(state, admin)
    );
    let mut checks = vec![
        Check::new(
            "Token revocations are recorded but enforcement is disabled",
            "/admin/tokens",
            Tone::Warn,
            Ok(i64::from(!state.config.token_revocation_check)),
        ),
        Check::new(
            "Collections with no active index version",
            "/admin/collections",
            Tone::Warn,
            collections
                .map(|rows| {
                    rows.iter()
                        .filter(|row| row.active_version.is_none())
                        .count() as i64
                })
                .map_err(|_| "Could not read collection operations.".into()),
        ),
    ];
    if let Some(transport) = state
        .console
        .transport()
        .filter(|t| !t.listener.serves_tls())
    {
        let label = if transport.public_url.as_ref().is_some_and(|url| url.https) {
            "Server listener serves plain HTTP (TLS terminated upstream)"
        } else {
            "Server listener serves plain HTTP (MUNARIUM_TLS=disabled)"
        };
        checks.push(Check::new(label, SERVER_SETTINGS, Tone::Warn, Ok(1)));
    }
    if state.config.outbound.allows_plaintext() {
        let mut targets = Vec::new();
        for (name, address) in [
            ("Matrix data plane", state.config.matrix_base_url.as_deref()),
            (
                "OIDC issuer",
                state
                    .console
                    .proxy
                    .as_ref()
                    .map(|proxy| proxy.verifier.issuer.as_str()),
            ),
        ] {
            if address.is_some_and(is_http) {
                targets.push(name.to_owned());
            }
        }
        if state
            .matrix
            .management
            .as_ref()
            .is_some_and(Client::control_uses_plaintext)
        {
            targets.push("Matrix control plane".into());
        }
        targets.extend(
            plain_endpoints
                .into_iter()
                .map(|name| format!("inference endpoint {name}")),
        );
        let targets = if targets.is_empty() {
            "none configured".into()
        } else {
            targets.join(", ")
        };
        checks.push(Check::new(
            format!("Server accepts plain HTTP targets (MUNARIUM_OUTBOUND_TLS=optional). Targets in use: {targets}"),
            SERVER_SETTINGS,
            Tone::Warn,
            Ok(1),
        ));
    }
    checks.extend(withdrawn);
    checks.extend(matrix_checks);
    checks.extend(inference_checks);
    (format!("{matrix_tile}{inference_tile}"), checks)
}

/// Whether this person may work on the review queue. `read_only` does not
/// answer that here, because for a custom role it speaks of the open page.
pub(super) fn may_review(admin: &AdminCtx) -> bool {
    !admin.tenant.disabled_mode
        && !admin.view_only
        && admin
            .operator
            .as_ref()
            .is_none_or(|op| op.role.allows_action("review.change"))
}

/// Certified answers that wait for a reviewer because their evidence changed.
/// Anybody who may not review them gets no entry, not even one with zero.
async fn withdrawn_answers(state: &AppState, admin: &AdminCtx) -> Option<Check> {
    let pool = state.pg_pool().filter(|_| may_review(admin))?;
    let read = munarium_store_pg::certified_notices::waiting(pool, &admin.tenant.tenant_id);
    let waiting = match tokio::time::timeout(BUDGET, read).await {
        Ok(Ok(waiting)) => Ok(waiting),
        Ok(Err(error)) => {
            tracing::warn!(%error, "withdrawn certified answers could not be counted");
            Err("Could not read certified answers.".into())
        }
        Err(_) => Err(OFFLINE.into()),
    };
    Some(Check::new(
        "Certified answers withdrawn because their evidence changed",
        WITHDRAWN,
        Tone::Warn,
        waiting,
    ))
}

pub(super) async fn server_tile(state: &AppState) -> String {
    let (store, replicas) = tokio::join!(
        tokio::time::timeout(BUDGET, state.store_ready()),
        tokio::time::timeout(BUDGET, crate::replica_fleet::live_replicas(state)),
    );
    let store = match store {
        Ok(true) => "ready",
        Ok(false) => "not ready",
        Err(_) => "unavailable",
    };
    let replicas = match replicas {
        Ok(Ok(rows)) => rows.len().to_string(),
        _ => "unavailable".into(),
    };
    tile(
        "Server",
        env!("CARGO_PKG_VERSION"),
        &format!("store {store} · live replicas {replicas}"),
    )
}

fn is_http(url: &str) -> bool {
    reqwest::Url::parse(url).is_ok_and(|url| url.scheme() == "http")
}

fn optional_tile(label: &str, setting: &str) -> String {
    format!(
        r#"<div class="tile muted" data-state="not-configured"><div class="label">{label}</div><div class="sub">{setting}</div></div>"#
    )
}

async fn matrix_read<T>(
    read: impl std::future::Future<Output = matrix_mgmt::ResultOf<T>>,
    tls: &Mutex<Option<&'static str>>,
) -> Result<T, String> {
    matrix_diagnostic(read, tls)
        .await
        .and_then(|result| result.map_err(|e| matrix_reason(&e)))
}

async fn matrix_diagnostic<T>(
    read: impl std::future::Future<Output = matrix_mgmt::ResultOf<T>>,
    tls: &Mutex<Option<&'static str>>,
) -> Result<matrix_mgmt::ResultOf<T>, String> {
    let result = tokio::time::timeout(BUDGET, read)
        .await
        .map_err(|_| OFFLINE.to_string())?;
    if let Err(matrix_mgmt::Error::Unreachable {
        tls: Some(reason), ..
    }) = &result
    {
        *tls.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(reason.as_str());
    }
    Ok(result)
}

fn matrix_reason(error: &matrix_mgmt::Error) -> String {
    use matrix_mgmt::Error::*;
    match error {
        NotConfigured(_) => "Matrix access is not configured.",
        StaleSignIn => "Sign in again to read Matrix.",
        Refused { .. } => "The read was refused.",
        NotSupported { .. } => "Matrix does not support this read.",
        Unreachable {
            tls: Some(reason), ..
        } => reason.as_str(),
        Unreachable { .. } => "Matrix could not be reached.",
        Failed { .. } => "Matrix did not return usable data.",
    }
    .into()
}

async fn matrix(state: &AppState, admin: &AdminCtx) -> (String, Vec<Check>) {
    let Some(client) = &state.matrix.management else {
        return (
            optional_tile("Matrix", "Set MUNARIUM_MATRIX_BASE_URL to connect Matrix."),
            Vec::new(),
        );
    };
    let id = uuid::Uuid::now_v7().to_string();
    let now = Utc::now();
    let tls = Mutex::new(None);
    let (version, queues, refusals, failed, refused, drift, denials, identity, config) = tokio::join!(
        matrix_diagnostic(client.version(&id), &tls),
        matrix_read(client.queues(admin, &id, &[]), &tls),
        matrix_read(client.refusals(admin, &id, &[("hours", "24")]), &tls),
        tokio::time::timeout(BUDGET, recent_jobs(client, admin, &id, "failed", now)),
        tokio::time::timeout(BUDGET, recent_jobs(client, admin, &id, "refused", now)),
        matrix_read(client.drift(admin, &id, &[]), &tls),
        tokio::time::timeout(BUDGET, pending_denials(client, admin, &id, &tls)),
        matrix_diagnostic(client.whoami(admin, &id), &tls),
        matrix_read(client.effective_config(admin, &id, &[]), &tls),
    );
    use matrix_mgmt::Error;
    let reachability = match &version {
        _ if state.matrix.breaker.is_open() => Ok(1),
        Err(_) | Ok(Err(Error::Unreachable { .. })) => Ok(1),
        Ok(Err(e)) => Err(matrix_reason(e)),
        Ok(Ok(_)) => Ok(0),
    };
    let tls = tls
        .into_inner()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let version = version.and_then(|v| v.map_err(|e| matrix_reason(&e)));
    let mismatch = version
        .as_ref()
        .map_err(Clone::clone)
        .and_then(version_mismatch);
    let failed = failed.unwrap_or_else(|_| Err(OFFLINE.into()));
    let refused = refused.unwrap_or_else(|_| Err(OFFLINE.into()));
    let contract_mismatch = version
        .as_ref()
        .is_ok_and(|v| contract_major_mismatch(&v.contract_version));
    let lockstep = match mismatch {
        _ if contract_mismatch => "contract major mismatch",
        Ok(1) => "version or contract mismatch",
        Ok(_) if version.as_ref().is_ok_and(|v| !v.server_configured) => {
            "Server not configured in Matrix"
        }
        Ok(_) => "exact",
        Err(_) => "lockstep unavailable",
    };
    let queued = queues.as_ref().map(|q| {
        q.queues
            .iter()
            .filter(|r| r.state == "queued")
            .map(|r| r.count)
            .sum()
    });
    let refusal_count = refusals
        .as_ref()
        .map(|r| r.refusals.iter().map(|row| row.count).sum());
    let display =
        |read: Result<i64, &String>| read.map_or_else(|_| "unavailable".into(), |n| n.to_string());
    let matrix_tile = tile(
        "Matrix",
        version
            .as_ref()
            .map_or("unavailable", |v| v.version.as_str()),
        &format!(
            "{lockstep} · queued {} · failed {} · refusals {} (24 h)",
            display(queued),
            display(failed.as_ref().copied()),
            display(refusal_count)
        ),
    );
    let mut identity_issue = None;
    let mapping = match identity {
        Ok(Ok(caller)) => {
            if !crate::matrix_mgmt::ActionRole::Mgmt.granted_in(&caller.roles) {
                identity_issue = Some("Matrix credential does not grant the mgmt role");
            }
            Ok(0)
        }
        Ok(Err(Error::Refused { code, .. })) if code == "operator_auth_not_configured" => {
            identity_issue = Some("Matrix operator authentication is not configured");
            Ok(0)
        }
        Ok(Err(Error::Refused { code, .. }))
            if matches!(
                code.as_str(),
                "operator_tenant_mismatch"
                    | "matrix_identity_mismatch"
                    | "operator_not_mapped"
                    | "operator_mapping_ambiguous"
                    | "operator_groups_overage"
            ) =>
        {
            Ok(1)
        }
        Ok(Err(e)) => Err(matrix_reason(&e)),
        Err(e) => Err(e),
    };
    let mut checks = vec![
        Check::new(
            "Matrix unreachable or its circuit breaker is open",
            MATRIX,
            Tone::Bad,
            reachability,
        ),
        Check::new(
            "Matrix version or contract mismatch",
            MATRIX,
            Tone::Warn,
            mismatch,
        ),
        Check::new(
            "Matrix jobs failed in the last 24 hours",
            "/admin/matrix/jobs?state=failed",
            Tone::Bad,
            failed,
        ),
        Check::new(
            "Matrix jobs refused in the last 24 hours",
            "/admin/matrix/jobs?state=refused",
            Tone::Warn,
            refused,
        ),
        Check::new(
            "Matrix queues with a queued job older than 15 minutes",
            "/admin/matrix/jobs?state=queued",
            Tone::Warn,
            queues.map(|q| {
                q.queues
                    .iter()
                    .filter(|r| {
                        r.state == "queued" && r.oldest_age_seconds.is_some_and(|age| age > 900)
                    })
                    .count() as i64
            }),
        ),
        Check::new(
            "Unacknowledged Matrix document denials",
            "/admin/matrix/document-sources",
            Tone::Warn,
            denials.unwrap_or_else(|_| Err(OFFLINE.into())),
        ),
        Check::new(
            "Operator mapping differs between Server and Matrix",
            "/admin/operators",
            Tone::Bad,
            mapping,
        ),
        Check::new(
            "Matrix listener serves plain HTTP",
            MATRIX_SETTINGS,
            Tone::Warn,
            if client.control_uses_plaintext()
                || state.config.matrix_base_url.as_deref().is_some_and(is_http)
            {
                Ok(1)
            } else {
                matrix_setting(&config, "TLS", "disabled")
            },
        ),
        Check::new(
            "Matrix accepts plain HTTP targets",
            MATRIX_SETTINGS,
            Tone::Warn,
            matrix_setting(&config, "OUTBOUND_TLS", "optional"),
        ),
    ];
    if let Some(label) = identity_issue {
        checks.push(Check::new(label, "/admin/operators", Tone::Bad, Ok(1)));
    }
    if contract_mismatch {
        checks.push(Check::new(
            "Matrix contract major version differs. Server refuses Matrix evidence.",
            MATRIX,
            Tone::Bad,
            Ok(1),
        ));
    }
    if let Some(reason) = tls {
        checks.push(Check::new(
            format!("Matrix TLS handshake failed ({reason})"),
            MATRIX_SETTINGS,
            Tone::Bad,
            Ok(1),
        ));
    }
    match drift {
        Ok(report) => checks.extend(report.assets.iter().map(drift_check)),
        Err(error) => checks.push(Check::new(
            "Matrix assets drifted from git",
            REGISTRY,
            Tone::Warn,
            Err(error),
        )),
    }
    (matrix_tile, checks)
}

fn contract_major_mismatch(version: &str) -> bool {
    // Match the evidence manifest compatibility check.
    version.trim().split('.').next()
        != munarium_core::matrix_pin::CONTRACT_VERSION
            .trim()
            .split('.')
            .next()
}

fn version_mismatch(version: &dto::VersionResponse) -> Result<i64, String> {
    if version.capabilities.is_none()
        || matches!(
            version.server_compatibility.as_deref(),
            Some("minor_drift" | "minor_behind" | "major_mismatch")
        )
    {
        return Ok(1);
    }
    match version.server_compatibility.as_deref() {
        Some("exact") => Ok(0),
        _ if version.capabilities.is_some() && !version.server_configured => Ok(0),
        _ => Err("Matrix did not report lockstep compatibility.".into()),
    }
}

fn matrix_setting(
    config: &Result<dto::EffectiveConfigResponse, String>,
    name: &str,
    warning: &str,
) -> Result<i64, String> {
    config
        .as_ref()
        .map_err(Clone::clone)?
        .settings
        .iter()
        .find(|row| row.name == name)
        .and_then(|row| row.value.as_deref())
        .map(|value| i64::from(value == warning))
        .ok_or_else(|| format!("Matrix did not report {name}."))
}

fn drift_check(asset: &dto::DriftedAssetRow) -> Check {
    let path = match asset.kind.as_deref() {
        Some("DataSource") => Some("datasources"),
        Some("DocumentSource") => Some("document-sources"),
        Some("QueryContract") => Some("contracts"),
        Some("QueryDocument") => Some("query-documents"),
        Some("MetricView") => Some("metricviews"),
        Some("DataView") => Some("dataviews"),
        Some("ClaimMapping") => Some("mappings"),
        _ => None,
    };
    let href = path.map_or_else(
        || REGISTRY.to_owned(),
        |path| format!("{REGISTRY}/{path}/{}", urlencode(&asset.asset_ref)),
    );
    let label = asset.kind.as_deref().map_or_else(
        || {
            format!(
                "Matrix asset {} drifted from git. Matrix did not report the kind",
                asset.asset_ref
            )
        },
        |kind| format!("Matrix {kind} {} drifted from git", asset.asset_ref),
    );
    Check::new(label, &href, Tone::Warn, Ok(1))
}

async fn recent_jobs(
    client: &Client,
    admin: &AdminCtx,
    id: &str,
    state: &str,
    now: DateTime<Utc>,
) -> Result<i64, String> {
    let cutoff = now - TimeDelta::hours(24);
    let mut cursor = None::<String>;
    let mut count = 0;
    loop {
        let mut query = vec![("state", state), ("limit", "200")];
        if let Some(value) = &cursor {
            query.push(("cursor", value));
        }
        let page = client
            .jobs(admin, id, &query)
            .await
            .map_err(|e| matrix_reason(&e))?;
        for row in page.jobs {
            let updated = DateTime::parse_from_rfc3339(&row.updated_at)
                .or_else(|_| DateTime::parse_from_str(&row.updated_at, "%Y-%m-%d %H:%M:%S%.f%#z"))
                .map_err(|_| "Matrix did not return a usable job timestamp.")?;
            if updated >= cutoff {
                count += 1;
            }
        }
        match page.next_cursor {
            None => return Ok(count),
            next if next == cursor => return Err("Matrix repeated a jobs page.".into()),
            next => cursor = next,
        }
    }
}

async fn pending_denials(
    client: &Client,
    admin: &AdminCtx,
    id: &str,
    tls: &Mutex<Option<&'static str>>,
) -> Result<i64, String> {
    let mut after = None::<String>;
    let mut count = 0;
    loop {
        let query = after.as_deref().map(|cursor| [("after", cursor)]);
        let page = matrix_read(
            client.document_denials(admin, id, query.as_ref().map_or(&[], |q| q.as_slice())),
            tls,
        )
        .await?;
        count += page.events.len() as i64;
        match page.next {
            None => return Ok(count),
            next if next == after => return Err("Matrix repeated a document denials page.".into()),
            next => after = next,
        }
    }
}

async fn inference(state: &Arc<AppState>, admin: &AdminCtx) -> (String, Vec<Check>, Vec<String>) {
    let Some(pool) = state.pg_pool() else {
        return (
            optional_tile(
                "Inference",
                "No endpoint configured. Inference requires PostgreSQL.",
            ),
            Vec::new(),
            Vec::new(),
        );
    };
    let tenant = &admin.tenant.tenant_id;
    let deadline = tokio::time::Instant::now() + BUDGET;
    let mut checks = Vec::new();
    let configs = crate::inference::load_configs(pool, tenant);
    let (configs, configs_available) = match tokio::time::timeout_at(deadline, configs).await {
        Ok(Ok((configs, unreadable))) => (configs, unreadable == 0),
        _ => (Vec::new(), false),
    };
    if !configs_available {
        checks.push(Check::new(
            "Inference endpoint inventory",
            INFERENCE,
            Tone::Warn,
            Err("Could not read all stored endpoint configurations.".into()),
        ));
    }
    let now = Utc::now();
    let report = op_inference_report(
        state,
        tenant,
        InferenceReportQuery {
            from: Some(now - TimeDelta::hours(24)),
            to: Some(now + TimeDelta::minutes(1)),
        },
    );
    let fallbacks = store::fallbacks(pool, tenant, now - TimeDelta::hours(1));
    let (report, fallbacks, observations, probes) = tokio::join!(
        tokio::time::timeout_at(deadline, report),
        tokio::time::timeout_at(deadline, fallbacks),
        observe_inference(state, tenant, &configs, deadline),
        tokio::time::timeout_at(deadline, probe_checks(pool, tenant, &configs)),
    );
    checks.push(Check::new(
        "Inference fallbacks in the last hour",
        INFERENCE,
        Tone::Warn,
        fallbacks
            .ok()
            .and_then(Result::ok)
            .ok_or_else(|| "Could not read inference fallbacks.".into()),
    ));
    match probes {
        Ok(Ok(probes)) => checks.extend(probes),
        _ => checks.push(Check::new(
            "Inference probes for enrolled collections",
            "/admin/inference/bindings",
            Tone::Warn,
            Err("Could not read current conformance probes.".into()),
        )),
    }

    let mut ready = 0;
    let mut readiness_available = configs_available;
    let mut plaintext_targets = Vec::new();
    for config in &configs {
        let name = &config.doc.metadata.name;
        let href = super::inference::endpoint_path(name);
        let plaintext = config.doc.spec.endpoint.as_deref().is_some_and(is_http);
        let refused = plaintext && !state.config.outbound.allows_plaintext();
        if plaintext {
            let label = if refused {
                format!("Stored inference endpoint refused because it uses plain HTTP: {name}")
            } else {
                plaintext_targets.push(name.clone());
                format!("Plain HTTP inference endpoint: {name}")
            };
            checks.push(Check::new(label, &href, Tone::Warn, Ok(1)));
        }
        let observed = observations.get(name);
        let readiness = match observed {
            Some(o) if o.readiness_issue.is_some() => {
                readiness_available &= !o.readiness_unavailable;
                Ok(1)
            }
            Some(o) if o.readiness_unavailable => {
                readiness_available = false;
                Err("No usable endpoint readiness response.".into())
            }
            Some(o) => {
                ready += i64::from(o.readiness == "ready");
                Ok(0)
            }
            None if refused => Ok(0),
            None => {
                readiness_available = false;
                Err("No recent live result.".into())
            }
        };
        let label = observed.and_then(|o| o.readiness_issue).map_or_else(
            || format!("Inference readiness: {name}"),
            |issue| format!("Inference endpoint {issue}: {name}"),
        );
        checks.push(Check::new(label, &href, Tone::Bad, readiness));
        if let Some(reason) = observed.and_then(|o| o.tls_issue) {
            checks.push(Check::new(
                format!("Inference TLS handshake failed ({reason}): {name}"),
                &href,
                Tone::Bad,
                Ok(1),
            ));
        }
        if !refused {
            checks.push(Check::new(
                format!("Inference model or dimension mismatch: {name}"),
                &href,
                Tone::Warn,
                observed
                    .and_then(|o| o.mismatched_models)
                    .ok_or_else(|| "No usable model listing.".into()),
            ));
        }
    }
    let product_tile = if configs_available && configs.is_empty() {
        optional_tile("Inference", "No endpoint configured.")
    } else {
        let (attempts, failed) = match report {
            Ok(Ok(report)) => (
                report
                    .endpoints
                    .iter()
                    .map(|row| row.attempts)
                    .sum::<i64>()
                    .to_string(),
                report
                    .endpoints
                    .iter()
                    .filter_map(|row| row.outcomes.get("failed"))
                    .sum::<i64>()
                    .to_string(),
            ),
            _ => ("unavailable".into(), "unavailable".into()),
        };
        let endpoints = if configs_available {
            configs.len().to_string()
        } else {
            "unavailable".into()
        };
        let ready = if readiness_available {
            ready.to_string()
        } else {
            "unavailable".into()
        };
        tile(
            "Inference",
            &endpoints,
            &format!("endpoints · ready {ready} · attempts {attempts} · failures {failed} (24 h)"),
        )
    };
    (product_tile, checks, plaintext_targets)
}

async fn observe_inference(
    state: &Arc<AppState>,
    tenant: &str,
    configs: &[LoadedConfig],
    deadline: tokio::time::Instant,
) -> BTreeMap<String, super::inference::Observation> {
    use tokio::task::JoinSet;
    let mut observations = BTreeMap::new();
    let mut live = JoinSet::new();
    for config in configs {
        let name = &config.doc.metadata.name;
        if let Some(cached) = state.inference.console_status.recent(tenant, config) {
            observations.insert(name.clone(), cached);
            continue;
        }
        if live.len() >= 8 {
            match tokio::time::timeout_at(deadline, live.join_next()).await {
                Ok(Some(Ok(Some((name, observation))))) => {
                    observations.insert(name, observation);
                }
                Ok(_) => {}
                Err(_) => return observations,
            }
        }
        let state = Arc::clone(state);
        let tenant = tenant.to_owned();
        let config = config.clone();
        live.spawn(munarium_providers::request_context::inherit(async move {
            let status = inference_status_for_config(&state.inference, &tenant, &config)
                .await
                .ok()?;
            Some((
                config.doc.metadata.name.clone(),
                state
                    .inference
                    .console_status
                    .record(&tenant, &config, &status),
            ))
        }));
    }
    while let Ok(Some(result)) = tokio::time::timeout_at(deadline, live.join_next()).await {
        if let Ok(Some((name, observation))) = result {
            observations.insert(name, observation);
        }
    }
    observations
}

async fn probe_checks(
    pool: &sqlx::PgPool,
    tenant: &str,
    configs: &[LoadedConfig],
) -> munarium_core::Result<Vec<Check>> {
    let enrolled = store::enrolled(pool, tenant).await?;
    let mut checks = Vec::new();
    for (name, count) in enrolled {
        let current =
            if let Some(config) = configs.iter().find(|item| item.doc.metadata.name == name) {
                store::current_probe(pool, tenant, &name, &config.hash, config.text_changed_at)
                    .await?
                    .is_some_and(|(_, passed)| passed)
            } else {
                false
            };
        checks.push(Check::new(
            format!("Enrolled collections with a missing or invalid inference probe: {name}"),
            &super::inference::endpoint_path(&name),
            Tone::Warn,
            Ok(if current { 0 } else { count }),
        ));
    }
    Ok(checks)
}

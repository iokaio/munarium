// SPDX-License-Identifier: Apache-2.0
//! Tenant-scoped inference observations and console actions.

use std::{
    collections::HashMap,
    fmt::Write as _,
    sync::{Arc, Mutex},
};

use axum::{
    extract::{rejection::FormRejection, Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Form, Router,
};
use chrono::{DateTime, Utc};
use munarium_core::{KernelError, Result};
use munarium_providers::{
    openai_compatible::{compose_base, endpoint_fingerprint},
    ProviderSpec,
};
use serde::Deserialize;
use sqlx::PgPool;

use super::{
    admin_auth,
    inventory::urlencode,
    render,
    states::{self, Cli, FormRefusal, Panel, Review, TlsReason},
    AdminCtx,
};
use crate::{
    charts::esc,
    console_audit::{record_action, Completion, ServerAction},
    inference::report::{op_inference_report, EndpointReport, InferenceReportQuery},
    inference::{
        load_config, op_inference_status, op_probe_with_review, InferenceStatusResponse,
        LoadedConfig, StatusCheck, StatusState,
    },
    state::AppState,
};

const ENDPOINTS: &str = "/admin/inference";
const BINDINGS: &str = "/admin/inference/bindings";
const ACTIVE: &str = "inference endpoints";
const TITLE: &str = "Inference endpoints";
const GUIDE: &str = "guides/inference-endpoints.md";
const PROBE: &str = "inference.probe";

pub(super) fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route(ENDPOINTS, get(endpoints))
        .route(BINDINGS, get(bindings))
        .route("/admin/inference/{name}", get(detail))
        .route("/admin/inference/{name}/check", post(check))
        .route(
            "/admin/inference/{name}/probe",
            get(review_probe).post(probe),
        )
}

pub(super) fn endpoint_path(name: &str) -> String {
    // The literal bindings tab belongs to the collection inventory.
    let segment = if name == "bindings" {
        "%62indings".into()
    } else {
        urlencode(name)
    };
    format!("{ENDPOINTS}/{segment}")
}

pub(super) fn endpoint_link(name: &str) -> String {
    format!(
        r#"<code><a href="{}">{}</a></code>"#,
        esc(&endpoint_path(name)),
        esc(name)
    )
}

#[derive(Clone)]
pub(super) struct Observation {
    checked: DateTime<Utc>,
    last_answer: Option<DateTime<Utc>>,
    version: Option<String>,
    pub(super) readiness: &'static str,
    pub(super) readiness_issue: Option<&'static str>,
    pub(super) readiness_unavailable: bool,
    pub(super) tls_issue: Option<&'static str>,
    pub(super) mismatched_models: Option<i64>,
}

#[derive(Default)]
pub(crate) struct InferenceStatusCache {
    entries: Mutex<HashMap<(String, String), CachedObservation>>,
}

struct CachedObservation {
    revision: String,
    observation: Observation,
}

impl InferenceStatusCache {
    fn get(&self, tenant: &str, config: &LoadedConfig) -> Option<Observation> {
        let entries = self.entries.lock().ok()?;
        let cached = entries.get(&(tenant.into(), config.doc.metadata.name.clone()))?;
        (cached.revision == config.review_revision()).then(|| cached.observation.clone())
    }

    pub(super) fn recent(&self, tenant: &str, config: &LoadedConfig) -> Option<Observation> {
        self.get(tenant, config)
            .filter(|observed| Utc::now() - observed.checked < chrono::Duration::seconds(30))
    }

    pub(super) fn record(
        &self,
        tenant: &str,
        config: &LoadedConfig,
        status: &InferenceStatusResponse,
    ) -> Observation {
        let checked = Utc::now();
        let answered = |state: &StatusState, reason| {
            !matches!(state, StatusState::Unreachable) && reason != Some("credential_unavailable")
        };
        let mut observation = Observation {
            checked,
            last_answer: (answered(&status.readiness.state, status.readiness.reason)
                || answered(&status.models.state, status.models.reason))
            .then_some(checked),
            version: status
                .readiness
                .data
                .as_ref()
                .and_then(|value| value.version.clone()),
            readiness: status_label(&status.readiness.state),
            readiness_issue: [
                (&status.readiness.state, status.readiness.reason),
                (&status.models.state, status.models.reason),
            ]
            .into_iter()
            .find_map(|(state, reason)| {
                (matches!(
                    state,
                    StatusState::NotReady | StatusState::Refused | StatusState::Unreachable
                ) && reason != Some("plaintext_refused"))
                .then(|| status_label(state))
            }),
            readiness_unavailable: matches!(
                status.readiness.state,
                StatusState::Error | StatusState::Unverified
            ),
            tls_issue: [status.readiness.reason, status.models.reason]
                .into_iter()
                .flatten()
                .find(|reason| reason.starts_with("tls_")),
            mismatched_models: status.models.data.as_ref().map(|_| {
                status
                    .comparison
                    .iter()
                    .filter(|row| {
                        matches!(
                            row.reason,
                            Some("model_not_listed" | "stage_mismatch" | "dimension_mismatch")
                        )
                    })
                    .count() as i64
            }),
        };
        if let Ok(mut entries) = self.entries.lock() {
            let key = (tenant.into(), config.doc.metadata.name.clone());
            let revision = config.review_revision();
            if let Some(old) = entries.get(&key) {
                if old.revision == revision {
                    observation.last_answer =
                        observation.last_answer.or(old.observation.last_answer);
                    observation.version = observation
                        .version
                        .or_else(|| old.observation.version.clone());
                }
            }
            if entries.len() >= 1024 && !entries.contains_key(&key) {
                if let Some(oldest) = entries
                    .iter()
                    .min_by_key(|(_, cached)| cached.observation.checked)
                    .map(|(key, _)| key.clone())
                {
                    entries.remove(&oldest);
                }
            }
            entries.insert(
                key,
                CachedObservation {
                    revision,
                    observation: observation.clone(),
                },
            );
        }
        observation
    }
}

fn disabled(state: &AppState) -> String {
    if state.inference.enabled() {
        String::new()
    } else {
        format!(
            r#"<div class="card" data-state="not-configured">Inference is disabled on this replica. Set <code>MUNARIUM_INFERENCE=enabled</code> to allow inference and conformance probes. See {}.</div>"#,
            super::link(
                &format!("{}{GUIDE}", super::DOCS_BASE),
                "the inference guide"
            )
        )
    }
}

fn store_required() -> String {
    Panel::NotConfigured {
        feature: "Inference requires the PostgreSQL store",
        setting: "MUNARIUM_DATABASE_URL",
        guide: GUIDE,
    }
    .render()
}

fn error_panel(message: &str) -> String {
    let id = uuid::Uuid::now_v7().to_string();
    tracing::warn!(request_id = %id, "{message}");
    Panel::Error {
        message,
        request_id: &id,
    }
    .render()
}

fn operation_error(admin: &AdminCtx, error: &KernelError) -> Response {
    let (status, body) = match error {
        KernelError::NotFound { .. } => (
            StatusCode::NOT_FOUND,
            Panel::Empty {
                appears: "Endpoint configuration",
                creates: "Apply an openai-compatible ProviderConfig for this tenant.",
            }
            .render(),
        ),
        KernelError::InvalidInput(_) => (
            StatusCode::UNPROCESSABLE_ENTITY,
            error_panel(
                "The inference configuration or replica settings do not allow this operation.",
            ),
        ),
        _ => (
            StatusCode::INTERNAL_SERVER_ERROR,
            error_panel("Could not read inference data."),
        ),
    };
    (status, render(admin, ACTIVE, TITLE, &body)).into_response()
}

#[derive(sqlx::FromRow)]
struct Probe {
    probed_at: DateTime<Utc>,
    probed_by: String,
    passed: bool,
    config_hash: String,
}

fn probe_summary(probe: Option<&Probe>, config: &LoadedConfig) -> String {
    let Some(probe) = probe else {
        return "No probe recorded".into();
    };
    let current = probe.config_hash == config.hash && probe.probed_at > config.text_changed_at;
    format!(
        "{} · {} · {} · {}",
        if probe.passed { "passed" } else { "failed" },
        if current {
            "current configuration"
        } else {
            "older configuration"
        },
        states::timestamp(&probe.probed_at),
        esc(&probe.probed_by)
    )
}

fn transport(spec: &ProviderSpec) -> (String, &'static str, Option<String>) {
    let Some(base) = spec
        .endpoint
        .as_deref()
        .and_then(|value| compose_base(value).ok())
    else {
        return ("Host unavailable".into(), "", None);
    };
    let scheme = if base.starts_with("http://") {
        "plain HTTP"
    } else {
        "HTTPS"
    };
    let host = reqwest::Url::parse(&base)
        .ok()
        .and_then(|url| url.host_str().map(str::to_owned))
        .unwrap_or_else(|| "Host unavailable".into());
    (host, scheme, Some(endpoint_fingerprint(&base)))
}

fn credential(spec: &ProviderSpec) -> &'static str {
    match munarium_providers::resolve_config_credential(spec) {
        Ok(Some(_)) => "present",
        Ok(None) => "no credential required",
        Err(_) => "absent",
    }
}

async fn report(state: &AppState, tenant: &str) -> Result<Vec<EndpointReport>> {
    Ok(op_inference_report(
        state,
        tenant,
        InferenceReportQuery {
            from: None,
            to: None,
        },
    )
    .await?
    .endpoints)
}

async fn endpoints(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let admin = match admin_auth(&state, &headers).await {
        Ok(admin) => admin,
        Err(response) => return response,
    };
    let result = match state.pg_pool() {
        Some(pool) => endpoint_rows(&state, pool, &admin.tenant.tenant_id).await,
        None => Ok(store_required()),
    };
    let body = result.unwrap_or_else(|_| error_panel("Could not read the endpoint inventory."));
    render(
        &admin,
        ACTIVE,
        TITLE,
        &format!("{}{body}", disabled(&state)),
    )
}

async fn endpoint_rows(state: &AppState, pool: &PgPool, tenant: &str) -> Result<String> {
    let configs: Vec<(String, DateTime<Utc>)> = sqlx::query_as(
        "SELECT yaml, text_changed_at FROM provider_configs WHERE tenant_id = $1 ORDER BY name",
    )
    .bind(tenant)
    .fetch_all(pool)
    .await
    .map_err(crate::inference::storage)?;
    let mut invalid = false;
    let configs: Vec<_> = configs
        .iter()
        .filter_map(
            |(yaml, changed)| match LoadedConfig::parse(yaml, *changed) {
                Ok(config) => Some(config),
                Err("config_kind") => None,
                Err(_) => {
                    invalid = true;
                    None
                }
            },
        )
        .collect();
    let invalid = if invalid {
        error_panel("One or more stored provider configurations could not be read.")
    } else {
        String::new()
    };
    if configs.is_empty() {
        if !invalid.is_empty() {
            return Ok(invalid);
        }
        return Ok(Panel::Empty {
            appears: "OpenAI-compatible inference endpoints",
            creates: "Apply an endpoint configuration to see it here.",
        }
        .render());
    }
    let probes: Vec<(String, DateTime<Utc>, String, bool, String)> = sqlx::query_as(
        "SELECT DISTINCT ON (provider_config) provider_config, probed_at, probed_by, passed, config_hash
         FROM inference_probes WHERE tenant_id = $1
         ORDER BY provider_config, probed_at DESC, probe_id DESC"
    ).bind(tenant).fetch_all(pool).await.map_err(crate::inference::storage)?;
    let probes: HashMap<_, _> = probes
        .into_iter()
        .map(|(name, probed_at, probed_by, passed, config_hash)| {
            (
                name,
                Probe {
                    probed_at,
                    probed_by,
                    passed,
                    config_hash,
                },
            )
        })
        .collect();
    let enrolled: HashMap<String, i64> = sqlx::query_as(
        "SELECT provider_config, count(*) FROM collection_inference_bindings
         WHERE tenant_id = $1 AND state = 'enrolled' GROUP BY provider_config",
    )
    .bind(tenant)
    .fetch_all(pool)
    .await
    .map_err(crate::inference::storage)?
    .into_iter()
    .collect();
    let stats: HashMap<_, _> = report(state, tenant)
        .await?
        .into_iter()
        .map(|summary| (summary.provider_config.clone(), summary))
        .collect();
    let rows = configs
        .iter()
        .map(|config| {
            let name = &config.doc.metadata.name;
            let spec = &config.doc.spec;
            let (host, scheme, _) = transport(spec);
            let (attempts, failed) = stats.get(name).map_or((0, 0), |stats| {
                (
                    stats.attempts,
                    stats.outcomes.get("failed").copied().unwrap_or_default(),
                )
            });
            let readiness = state
                .inference
                .console_status
                .recent(tenant, config)
                .map_or("No recent check", |observed| observed.readiness);
            vec![
                endpoint_link(name),
                format!("{} · {scheme}", esc(&host)),
                credential(spec).into(),
                probe_summary(probes.get(name), config),
                readiness.into(),
                enrolled.get(name).copied().unwrap_or_default().to_string(),
                attempts.to_string(),
                failed.to_string(),
            ]
        })
        .collect::<Vec<_>>();
    let table = Panel::Ok(states::stacked_table(
        &[
            "Endpoint",
            "Transport",
            "Credential",
            "Last probe",
            "Cached readiness",
            "Enrolled collections",
            "Attempts (24 h)",
            "Failures (24 h)",
        ],
        &rows,
        "",
    ))
    .render();
    Ok(format!("{invalid}{table}"))
}

#[derive(sqlx::FromRow)]
struct BindingRow {
    collection_id: String,
    provider_config: String,
    embed_model: Option<String>,
    provider_yaml: Option<String>,
    rerank_model: Option<String>,
    state: String,
    revision: i64,
    last_action: Option<String>,
    last_actor: Option<String>,
    last_change: Option<DateTime<Utc>>,
}

async fn binding_rows(pool: &PgPool, tenant: &str, name: Option<&str>) -> Result<Vec<BindingRow>> {
    sqlx::query_as(
        "SELECT b.collection_id, b.provider_config, b.embedding->>'model' AS embed_model,
                p.yaml AS provider_yaml, b.rerank->>'model' AS rerank_model,
                b.state, b.revision, h.action AS last_action, h.actor AS last_actor, h.recorded_at AS last_change
           FROM collection_inference_bindings b
           LEFT JOIN provider_configs p ON p.tenant_id = b.tenant_id AND p.name = b.provider_config
           LEFT JOIN LATERAL (
               SELECT action, actor, recorded_at FROM collection_inference_binding_history
                WHERE tenant_id = b.tenant_id AND collection_id = b.collection_id
                ORDER BY revision DESC LIMIT 1
           ) h ON true
          WHERE b.tenant_id = $1 AND ($2::text IS NULL OR b.provider_config = $2)
          ORDER BY b.collection_id"
    ).bind(tenant).bind(name).fetch_all(pool).await.map_err(crate::inference::storage)
}

fn collection_link(id: &str) -> String {
    format!(
        r#"<a href="/admin/collections/{}">{}</a>"#,
        esc(&urlencode(id)),
        esc(id)
    )
}

fn render_bindings(rows: &[BindingRow]) -> String {
    if rows.is_empty() {
        return Panel::Empty {
            appears: "Collection inference bindings",
            creates: "Bind a collection through the inference API.",
        }
        .render();
    }
    let rows = rows
        .iter()
        .map(|row| {
            let dimensions = row
                .embed_model
                .as_ref()
                .and(row.provider_yaml.as_deref())
                .and_then(|yaml| munarium_providers::parse_provider_config(yaml).ok())
                .and_then(|doc| doc.spec.inference?.embed_dimensions);
            let last = match (&row.last_action, &row.last_actor, &row.last_change) {
                (Some(action), Some(actor), Some(at)) => format!(
                    "{} · {} · {}",
                    esc(action),
                    esc(actor),
                    states::timestamp(at)
                ),
                _ => "No history recorded".into(),
            };
            vec![
                collection_link(&row.collection_id),
                endpoint_link(&row.provider_config),
                optional(&row.embed_model),
                number(dimensions),
                optional(&row.rerank_model),
                esc(&row.state),
                row.revision.to_string(),
                last,
            ]
        })
        .collect::<Vec<_>>();
    Panel::Ok(states::stacked_table(
        &[
            "Collection",
            "Endpoint",
            "Embedding",
            "Declared dimensions",
            "Reranking",
            "State",
            "Revision",
            "Last change",
        ],
        &rows,
        "",
    ))
    .render()
}

async fn bindings(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let admin = match admin_auth(&state, &headers).await {
        Ok(admin) => admin,
        Err(response) => return response,
    };
    let body = match state.pg_pool() {
        Some(pool) => match binding_rows(pool, &admin.tenant.tenant_id, None).await {
            Ok(rows) => render_bindings(&rows),
            Err(_) => error_panel("Could not read the collection bindings."),
        },
        None => store_required(),
    };
    render(
        &admin,
        "inference bindings",
        "Inference bindings",
        &format!("{}{body}", disabled(&state)),
    )
}

fn optional(value: &Option<String>) -> String {
    value.as_deref().map_or_else(|| "—".into(), esc)
}

fn number<T: ToString>(value: Option<T>) -> String {
    value.map_or_else(|| "—".into(), |value| value.to_string())
}

pub(super) fn endpoint_config(config: &LoadedConfig, settings: bool) -> String {
    let spec = &config.doc.spec;
    let (host, scheme, fingerprint) = transport(spec);
    let profile = spec.inference.as_ref().cloned().unwrap_or_default();
    let display = |value: &str| format!("<code>{}</code>", esc(value));
    let joined = |values: &[String]| {
        if values.is_empty() {
            "—".into()
        } else {
            esc(&values.join(", "))
        }
    };
    let placement = profile.placement.as_ref().map_or_else(
        || "Not declared".into(),
        |p| {
            let processing = p
                .processing
                .iter()
                .map(|(key, value)| format!("{key}={value}"))
                .collect::<Vec<_>>()
                .join(", ");
            // The shared pool's tenant allowlist governs dispatch. Its other
            // tenants' identities are not needed for this tenant's inventory.
            format!("{} {}", p.mode.as_str(), esc(&processing))
        },
    );
    let transport = if settings && scheme == "plain HTTP" {
        format!(
            "{scheme}{}",
            super::settings::opt_out("plain HTTP, by explicit setting")
        )
    } else {
        scheme.into()
    };
    let mut rows = vec![
        ("host", display(&host)),
        ("transport", transport),
        ("credential", credential(spec).into()),
        ("embedding models", joined(&spec.models.embed)),
        ("reranking models", joined(&spec.models.rerank)),
        ("declared dimensions", number(profile.embed_dimensions)),
        ("maximum batch", profile.max_batch.unwrap_or(32).to_string()),
        (
            "maximum request bytes",
            profile.max_request_bytes.unwrap_or(65_536).to_string(),
        ),
        (
            "maximum attempts per call",
            profile.max_attempts.unwrap_or(2).to_string(),
        ),
        ("placement", placement),
        ("requests per minute", number(spec.budgets.rpm)),
        ("tokens per minute", number(spec.budgets.tpm)),
        ("daily token cap", number(spec.budgets.daily_total_tokens)),
        (
            "shadow daily token cap",
            number(spec.budgets.shadow_daily_tokens),
        ),
    ];
    if !settings {
        rows.insert(2, ("endpoint fingerprint", optional(&fingerprint)));
    }
    Panel::Ok(super::kv(&rows)).render()
}

async fn find(state: &AppState, tenant: &str, name: &str) -> Result<LoadedConfig> {
    let pool = state
        .pg_pool()
        .ok_or_else(|| KernelError::InvalidInput("inference requires PostgreSQL".into()))?;
    match load_config(pool, tenant, name).await? {
        Some(Ok(config)) => Ok(config),
        Some(Err("config_invalid")) => Err(KernelError::InvalidInput(
            "invalid inference configuration".into(),
        )),
        _ => Err(KernelError::NotFound {
            kind: "inference endpoint",
            id: name.into(),
        }),
    }
}

async fn detail(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
    headers: HeaderMap,
) -> Response {
    let admin = match admin_auth(&state, &headers).await {
        Ok(admin) => admin,
        Err(response) => return response,
    };
    detail_as(&state, &admin, &name).await
}

async fn detail_as(state: &AppState, admin: &AdminCtx, name: &str) -> Response {
    let tenant = &admin.tenant.tenant_id;
    let Some(pool) = state.pg_pool() else {
        return render(
            admin,
            ACTIVE,
            TITLE,
            &format!("{}{}", disabled(state), store_required()),
        );
    };
    let config = match find(state, tenant, name).await {
        Ok(config) => config,
        Err(error) => return operation_error(admin, &error),
    };
    let path = endpoint_path(name);
    let mut body = disabled(state);
    body.push_str("<h2>Stored configuration</h2>");
    body.push_str(&endpoint_config(&config, false));
    body.push_str("<h2>Live check</h2>");
    if admin.read_only() {
        body.push_str(r#"<div class="card" data-state="not-yet-available">Live check needs the mgmt role</div>"#);
    } else {
        match op_inference_status(&state.inference, tenant, name).await {
            Ok(status) => {
                let observed = state
                    .inference
                    .console_status
                    .record(tenant, &config, &status);
                body.push_str(&render_status(&status, &observed, &path));
            }
            Err(_) => body.push_str(&error_panel("Could not check this inference endpoint.")),
        }
        body.push_str(&states::tier_a_form(
            admin,
            &format!("{path}/check"),
            "Check now",
            "Check endpoint readiness and served models",
            &[],
        ));
        if state.inference.enabled() {
            let _ = write!(
                body,
                r#"<p><a href="{}/probe">Review conformance probe</a></p>"#,
                esc(&path)
            );
        }
    }
    body.push_str(
        &detail_storage(state, pool, tenant, &config)
            .await
            .unwrap_or_else(|_| error_panel("Could not read the endpoint's stored observations.")),
    );
    render(admin, ACTIVE, &format!("Inference endpoint: {name}"), &body)
}

#[derive(sqlx::FromRow)]
struct RecentAttempt {
    started_at: DateTime<Utc>,
    purpose: String,
    stage: String,
    model: String,
    outcome: String,
    reason: Option<String>,
    latency_ms: Option<i64>,
}

async fn detail_storage(
    state: &AppState,
    pool: &PgPool,
    tenant: &str,
    config: &LoadedConfig,
) -> Result<String> {
    let name = &config.doc.metadata.name;
    let probe: Option<Probe> = sqlx::query_as(
        "SELECT probed_at, probed_by, passed, config_hash FROM inference_probes
          WHERE tenant_id = $1 AND provider_config = $2
          ORDER BY probed_at DESC, probe_id DESC LIMIT 1",
    )
    .bind(tenant)
    .bind(name)
    .fetch_optional(pool)
    .await
    .map_err(crate::inference::storage)?;
    let summary = report(state, tenant)
        .await?
        .into_iter()
        .find(|entry| &entry.provider_config == name);
    let attempts: Vec<RecentAttempt> = sqlx::query_as(
        "SELECT started_at, purpose, stage, model, outcome, reason, latency_ms FROM inference_attempts
          WHERE tenant_id = $1 AND provider_config = $2 ORDER BY started_at DESC, attempt_id DESC LIMIT 20"
    ).bind(tenant).bind(name).fetch_all(pool).await.map_err(crate::inference::storage)?;
    let bindings = binding_rows(pool, tenant, Some(name)).await?;
    let collections: Vec<_> = bindings
        .iter()
        .map(|binding| binding.collection_id.as_str())
        .collect();
    let shadow: Vec<(String, i64)> = sqlx::query_as(
        "SELECT outcome, count(*) FROM inference_shadow_comparisons
          WHERE tenant_id = $1 AND collection_id = ANY($2)
            AND recorded_at >= now() - interval '24 hours'
          GROUP BY outcome ORDER BY outcome",
    )
    .bind(tenant)
    .bind(&collections)
    .fetch_all(pool)
    .await
    .map_err(crate::inference::storage)?;

    let last_probe = if probe.is_some() {
        Panel::Ok(format!("<p>{}</p>", probe_summary(probe.as_ref(), config))).render()
    } else {
        Panel::Empty {
            appears: "The last conformance probe",
            creates: "Run a probe to record its outcome.",
        }
        .render()
    };
    let summary = render_report(summary.as_ref());
    let attempts = if attempts.is_empty() {
        Panel::Empty {
            appears: "Recent inference attempts",
            creates: "Calls that reserve endpoint budget appear here.",
        }
        .render()
    } else {
        let rows = attempts
            .iter()
            .map(|row| {
                vec![
                    states::timestamp(&row.started_at),
                    esc(&row.purpose),
                    esc(&row.stage),
                    esc(&row.model),
                    esc(&row.outcome),
                    optional(&row.reason),
                    number(row.latency_ms),
                ]
            })
            .collect::<Vec<_>>();
        Panel::Ok(states::stacked_table(
            &[
                "Started",
                "Purpose",
                "Stage",
                "Model",
                "Outcome",
                "Reason",
                "Latency (ms)",
            ],
            &rows,
            "",
        ))
        .render()
    };
    let shadow = if shadow.is_empty() {
        Panel::Empty {
            appears: "Shadow comparisons for the collections currently bound here",
            creates: "Shadow-eligible reads create these comparisons.",
        }
        .render()
    } else {
        let rows = shadow
            .iter()
            .map(|(outcome, count)| vec![esc(outcome), count.to_string()])
            .collect::<Vec<_>>();
        Panel::Ok(states::stacked_table(
            &["Outcome", "Comparisons (24 h)"],
            &rows,
            "",
        ))
        .render()
    };
    Ok(format!(
        "<h2>Last conformance probe</h2>{last_probe}<h2>Attempts and fallbacks in 24 hours</h2>{summary}<h2>Recent attempts</h2>{attempts}<h2>Collections</h2>{}<h2>Shadow comparisons for currently bound collections</h2>{shadow}",
        render_bindings(&bindings),
    ))
}

fn render_report(summary: Option<&EndpointReport>) -> String {
    let Some(summary) = summary else {
        return Panel::Empty {
            appears: "The 24-hour inference report",
            creates: "Attempts and recorded fallbacks appear here.",
        }
        .render();
    };
    let rows = [
        ("Attempt outcome", &summary.outcomes),
        ("Attempt reason", &summary.attempt_reasons),
        ("Fallback reason", &summary.fallback_reasons),
    ]
    .into_iter()
    .flat_map(|(kind, counts)| {
        counts
            .iter()
            .map(move |(reason, count)| vec![kind.into(), esc(reason), count.to_string()])
    })
    .collect::<Vec<_>>();
    let latency = |sample: Option<f64>| {
        sample.map_or_else(|| "No measured samples".into(), |ms| format!("{ms:.1} ms"))
    };
    Panel::Ok(format!(
        "{}<p>Attempt latency is recorded from 1.6.0.</p>{}",
        super::kv(&[
            ("attempts", summary.attempts.to_string()),
            ("fallbacks", summary.fallbacks.to_string()),
            ("latency samples", summary.latency_samples.to_string()),
            ("p50 latency", latency(summary.p50_latency_ms)),
            ("p95 latency", latency(summary.p95_latency_ms)),
        ]),
        states::stacked_table(
            &["Category", "Outcome or reason", "Count"],
            &rows,
            "No breakdown recorded."
        )
    ))
    .render()
}

fn status_label(state: &StatusState) -> &'static str {
    match state {
        StatusState::Ready => "ready",
        StatusState::NotReady => "not ready",
        StatusState::Unverified => "unverified",
        StatusState::NotOffered => "not offered",
        StatusState::Refused => "refused",
        StatusState::Unreachable => "unreachable",
        StatusState::Error => "error",
    }
}

fn tls_reason(code: Option<&str>) -> Option<TlsReason> {
    match code? {
        "tls_not_trusted" => Some(TlsReason::NotTrusted),
        "tls_name_mismatch" => Some(TlsReason::NameMismatch),
        "tls_expired" => Some(TlsReason::Expired),
        "tls_not_yet_valid" => Some(TlsReason::NotYetValid),
        "tls_handshake_failed" => Some(TlsReason::HandshakeFailed),
        "plaintext_refused" => Some(TlsReason::PlaintextRefused),
        _ => None,
    }
}

fn render_status_check<T>(
    check: &StatusCheck<T>,
    version: &str,
    host: &str,
    path: &str,
    last_answer: Option<DateTime<Utc>>,
    render_data: impl FnOnce(&T) -> String,
) -> String {
    match check.state {
        StatusState::Ready => {
            Panel::Ok(check.data.as_ref().map(render_data).unwrap_or_default()).render()
        }
        StatusState::NotReady if check.reason == Some("backend_not_ready") => {
            error_panel("The endpoint is not ready (backend_not_ready).")
        }
        StatusState::NotReady => {
            error_panel("The endpoint did not report ready with at least one stage.")
        }
        StatusState::Unverified => error_panel(
            "The endpoint answered, but readiness is unverified (readiness_not_reported).",
        ),
        StatusState::NotOffered => format!(
            r#"<div class="card" data-state="not-supported"><span class="badge">not offered</span> Endpoint version {} does not offer <code>/readyz</code>.</div>"#,
            esc(version)
        ),
        StatusState::Refused => {
            let code = check.reason.unwrap_or("service_auth_required");
            let message = if code == "credential_unavailable" {
                "Server could not resolve the configured credential."
            } else {
                "The endpoint refused Server's credential."
            };
            Panel::Refused {
                service: "Inference endpoint",
                code,
                message,
                seen_as: None,
                request_id: &uuid::Uuid::now_v7().to_string(),
                registry: None,
            }
            .render()
        }
        StatusState::Unreachable => Panel::Unreachable {
            service: "Inference endpoint",
            host,
            last_good: last_answer,
            reload: path,
            tls: tls_reason(check.reason),
        }
        .render(),
        StatusState::Error => {
            error_panel("The inference endpoint returned an invalid or unsuccessful reply.")
        }
    }
}

fn render_readiness(
    status: &InferenceStatusResponse,
    version: &str,
    last_answer: Option<DateTime<Utc>>,
    path: &str,
) -> String {
    render_status_check(
        &status.readiness,
        version,
        &status.host,
        path,
        last_answer,
        |ready| {
            let rows = ready
                .stages
                .iter()
                .map(|stage| {
                    vec![
                        esc(&stage.stage),
                        esc(&stage.model),
                        esc(&stage.backend),
                        stage.retrieval_model.to_string(),
                        number(stage.dimensions),
                        optional(&stage.manifest_sha256),
                        format!(
                            "{} bytes per body · {} items · {} input tokens · {} batch tokens",
                            stage.limits.max_body_bytes,
                            stage.limits.max_items,
                            stage.limits.max_input_tokens,
                            stage.limits.max_batch_tokens
                        ),
                    ]
                })
                .collect::<Vec<_>>();
            states::stacked_table(
                &[
                    "Stage",
                    "Model",
                    "Backend",
                    "Retrieval model",
                    "Dimensions",
                    "Manifest digest",
                    "Limits",
                ],
                &rows,
                "No stage details.",
            )
        },
    )
}

pub(super) fn settings_readiness(
    state: &AppState,
    tenant: &str,
    config: &LoadedConfig,
    status: &InferenceStatusResponse,
    path: &str,
) -> String {
    let observed = state
        .inference
        .console_status
        .record(tenant, config, status);
    let version = observed.version.as_deref().unwrap_or("unreported");
    let current_version = status
        .readiness
        .data
        .as_ref()
        .and_then(|ready| ready.version.as_deref())
        .unwrap_or("unreported");
    let mut html = format!(
        "<p>Endpoint version {}. Readiness describes the worker that replied.</p>",
        esc(current_version)
    );
    html.push_str(&render_readiness(
        status,
        version,
        observed.last_answer,
        path,
    ));
    if let Some(ready) = &status.readiness.data {
        let profile = config
            .doc
            .spec
            .inference
            .as_ref()
            .cloned()
            .unwrap_or_default();
        let max_batch = profile.max_batch.unwrap_or(32) as u64;
        let max_bytes = profile.max_request_bytes.unwrap_or(65_536) as u64;
        for stage in &ready.stages {
            if max_batch > stage.limits.max_items || max_bytes > stage.limits.max_body_bytes {
                let _ = write!(
                    html,
                    r#"<p class="notice">Server batch or request size exceeds the disclosed {} limits.</p>"#,
                    esc(&stage.stage)
                );
            }
        }
    }
    html
}

fn render_status(status: &InferenceStatusResponse, observed: &Observation, path: &str) -> String {
    let version = observed.version.as_deref().unwrap_or("unreported");
    let last = observed
        .last_answer
        .as_ref()
        .map_or_else(|| "never".into(), states::timestamp);
    let readiness = render_readiness(status, version, observed.last_answer, path);
    let models = render_status_check(
        &status.models,
        version,
        &status.host,
        path,
        observed.last_answer,
        |models| {
            let rows = models
                .data
                .iter()
                .map(|model| {
                    vec![
                        esc(&model.id),
                        optional(&model.stage),
                        number(model.dimensions),
                        number(model.retrieval_model),
                    ]
                })
                .collect::<Vec<_>>();
            let served = states::stacked_table(
                &["Served model", "Stage", "Dimensions", "Retrieval model"],
                &rows,
                "The endpoint reported no served models.",
            );
            let comparisons = status
                .comparison
                .iter()
                .map(|model| {
                    vec![
                        esc(&model.model),
                        esc(model.stage),
                        esc(model.reason.unwrap_or("matches")),
                    ]
                })
                .collect::<Vec<_>>();
            let comparison = states::stacked_table(
                &["Configured model", "Stage", "Comparison"],
                &comparisons,
                "No models are configured for comparison.",
            );
            format!("{served}<h3>Model comparison</h3>{comparison}")
        },
    );
    format!(
        "<p class=\"context\">endpoint version {} · last answer {last}</p><p>Readiness describes the worker that replied.</p><h3>Readiness</h3>{readiness}<h3>Served models</h3>{models}",
        esc(version),
    )
}

#[derive(Deserialize)]
struct CheckForm {
    _csrf: String,
}

#[derive(Deserialize)]
struct ProbeForm {
    _csrf: String,
    plan: String,
}

fn form_error(admin: &AdminCtx, path: &str, error: FormRefusal) -> (Completion, Response) {
    let code = match error {
        FormRefusal::ReadOnly => "view-only",
        FormRefusal::Csrf => "csrf",
        FormRefusal::StalePlan => "stale-plan",
        FormRefusal::TypedMismatch => "invalid-confirmation",
    };
    Completion::Refused(code).respond(states::refusal_page(
        admin,
        ACTIVE,
        TITLE,
        error,
        (path, "Back to endpoint"),
    ))
}

fn complete(name: &str, kind: &str, result: Option<&serde_json::Value>) -> String {
    let (method, command) = if kind == "status" {
        ("GET", "status")
    } else {
        ("POST", "probe")
    };
    let api = format!(
        "{method} /v1/providers/{}/inference-{kind}",
        urlencode(name)
    );
    let cmd = format!(
        "mmctl inference {command} '{}'",
        name.replace('\'', "'\"'\"'")
    );
    states::complete_result(&api, Cli::Mmctl, Some(&cmd), "", result)
}

async fn check(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
    headers: HeaderMap,
    form: std::result::Result<Form<CheckForm>, FormRejection>,
) -> Response {
    let admin = match super::console_actions::action_auth(
        &state,
        &headers,
        ServerAction::InferenceCheck(None),
    )
    .await
    {
        Ok(admin) => admin,
        Err(response) => return response,
    };
    let tenant = &admin.tenant.tenant_id;
    let config = find(&state, tenant, &name).await;
    let target = config
        .as_ref()
        .ok()
        .map(|config| config.doc.metadata.name.as_str());
    record_action(
        &state,
        &admin,
        ServerAction::InferenceCheck(target),
        async {
            let path = endpoint_path(&name);
            let Ok(Form(form)) = form else {
                return Completion::Refused("invalid-form")
                    .respond(StatusCode::BAD_REQUEST.into_response());
            };
            if let Err(error) = states::check_tier_a(&admin, &form._csrf) {
                return form_error(&admin, &path, error);
            }
            let config = match &config {
                Ok(config) => config,
                Err(error) => {
                    return Completion::from_error(error).respond(operation_error(&admin, error))
                }
            };
            match op_inference_status(&state.inference, tenant, &name).await {
                Ok(status) => {
                    let observed = state
                        .inference
                        .console_status
                        .record(tenant, config, &status);
                    let result = serde_json::to_value(&status).ok();
                    let outcome = check_outcome(&status);
                    let body = format!(
                        "{}{}{}",
                        disabled(&state),
                        render_status(&status, &observed, &path),
                        complete(&name, "status", result.as_ref())
                    );
                    outcome.respond(render(&admin, ACTIVE, "Inference check result", &body))
                }
                Err(error) => {
                    Completion::from_error(&error).respond(operation_error(&admin, &error))
                }
            }
        },
    )
    .await
}

fn check_outcome(status: &InferenceStatusResponse) -> Completion {
    let checks = [
        (&status.readiness.state, status.readiness.reason),
        (&status.models.state, status.models.reason),
    ];
    for (state, reason) in checks {
        match state {
            StatusState::Unreachable => {
                return Completion::Unreachable(reason.unwrap_or("transport"))
            }
            StatusState::Refused => {
                return Completion::Refused(reason.unwrap_or("service_auth_required"))
            }
            StatusState::NotReady | StatusState::Unverified | StatusState::Error => {
                return Completion::Failed
            }
            StatusState::Ready | StatusState::NotOffered => {}
        }
    }
    Completion::Ok
}

async fn review_probe(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
    headers: HeaderMap,
) -> Response {
    let admin = match admin_auth(&state, &headers).await {
        Ok(admin) => admin,
        Err(response) => return response,
    };
    let path = endpoint_path(&name);
    let config = match find(&state, &admin.tenant.tenant_id, &name).await {
        Ok(config) => config,
        Err(error) => return operation_error(&admin, &error),
    };
    if !state.inference.enabled() {
        return render(&admin, ACTIVE, "Inference probe review", &disabled(&state));
    }
    let form = states::tier_b_review(
        &admin,
        &Review {
            action: PROBE,
            target: &name,
            revision: &config.review_revision(),
            confirm_path: &format!("{path}/probe"),
            button: "Run conformance probe",
            back: (&path, "Back to endpoint"),
            fields: "",
        },
    );
    let body = format!(
        "<p>The probe discovers served models, can spend this tenant's endpoint budget, and records the outcome.</p>{}{}{form}",
        endpoint_config(&config, false),
        probe_inputs(&config.doc.spec),
    );
    render(&admin, ACTIVE, &format!("Review probe: {name}"), &body)
}

fn probe_inputs(spec: &ProviderSpec) -> String {
    use crate::inference::{PROBE_EMBED_INPUTS, PROBE_RERANK_DOCUMENTS, PROBE_RERANK_QUERY};

    let mut inputs = vec![serde_json::json!({"GET": "/v1/models"})];
    if let Some(model) = spec.models.embed.first() {
        let dimensions = spec
            .inference
            .as_ref()
            .and_then(|profile| profile.embed_dimensions);
        inputs.push(serde_json::json!({"POST":"/v1/embeddings", "model":model, "dimensions":dimensions, "input":PROBE_EMBED_INPUTS}));
    }
    if let Some(model) = spec.models.rerank.first() {
        inputs.push(serde_json::json!({"POST":"/v1/rerank", "model":model, "query":PROBE_RERANK_QUERY, "documents":PROBE_RERANK_DOCUMENTS}));
    }
    format!(
        "<h2>Requests sent to the endpoint</h2>{}",
        super::json_block(&serde_json::Value::Array(inputs))
    )
}

async fn probe(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
    headers: HeaderMap,
    form: std::result::Result<Form<ProbeForm>, FormRejection>,
) -> Response {
    let admin = match super::console_actions::action_auth(
        &state,
        &headers,
        ServerAction::InferenceProbe(None),
    )
    .await
    {
        Ok(admin) => admin,
        Err(response) => return response,
    };
    let tenant = &admin.tenant.tenant_id;
    let config = find(&state, tenant, &name).await;
    let target = config
        .as_ref()
        .ok()
        .map(|config| config.doc.metadata.name.as_str());
    record_action(
        &state,
        &admin,
        ServerAction::InferenceProbe(target),
        async {
            let path = endpoint_path(&name);
            let Ok(Form(form)) = form else {
                return Completion::Refused("invalid-form")
                    .respond(StatusCode::BAD_REQUEST.into_response());
            };
            if let Err(error) = states::check_tier_a(&admin, &form._csrf) {
                return form_error(&admin, &path, error);
            }
            let config = match &config {
                Ok(config) => config,
                Err(error) => {
                    return Completion::from_error(error).respond(operation_error(&admin, error))
                }
            };
            let revision = config.review_revision();
            if let Err(error) =
                states::check_tier_b(&admin, &form._csrf, PROBE, &name, &revision, &form.plan)
            {
                return form_error(&admin, &path, error);
            }
            let caller = admin
                .operator
                .as_ref()
                .map_or("admin-console", |operator| operator.subject.as_str());
            match op_probe_with_review(&state.inference, tenant, caller, &name, Some(&revision))
                .await
            {
                Ok(probe) => {
                    let outcome = if probe.passed {
                        Completion::Ok
                    } else {
                        Completion::Failed
                    };
                    let headline = if probe.passed {
                        "Probe passed."
                    } else {
                        "Probe failed."
                    };
                    let result = serde_json::to_value(&probe).ok();
                    let body = format!(
                        "<p>{headline}</p>{}",
                        complete(&name, "probe", result.as_ref())
                    );
                    outcome.respond(render(&admin, ACTIVE, "Inference probe result", &body))
                }
                Err(KernelError::HeadConflict { .. }) => {
                    form_error(&admin, &path, FormRefusal::StalePlan)
                }
                Err(error) => {
                    Completion::from_error(&error).respond(operation_error(&admin, &error))
                }
            }
        },
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        config::AuthMode,
        dashboard::{
            page_harness::{page_failures, Case},
            VIEW_ONLY_HEADER,
        },
        providers_api::usage_tests::test_config,
        test_support::{
            certs::RunPki,
            stubs::{self, Condition, Reply, Stub, Transport},
        },
    };
    use axum::{
        body::{to_bytes, Body},
        http::{header, Request},
    };
    use munarium_providers::outbound::OutboundPolicy;
    use serde_json::json;
    use tower::ServiceExt;

    const TOKEN: &str = "s18secretmarker-s14-management";
    const OTHER: &str = "s18secretmarker-s14-other";
    const BEARER: &str = "s18secretmarker-s14-endpoint";
    const DETAIL: &str = "/admin/inference/fixture";
    const PROBE_PATH: &str = "/admin/inference/fixture/probe";

    async fn pg_state(pki: &RunPki) -> Option<(Arc<AppState>, String, String)> {
        let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
            eprintln!("S-14 PostgreSQL fixtures require MUNARIUM_TEST_DATABASE_URL");
            return None;
        };
        let tenant = format!("s14-{}", uuid::Uuid::new_v4());
        let other = format!("{tenant}-other");
        let auth = AuthMode::Static(vec![
            (
                TOKEN.into(),
                tenant.clone(),
                crate::config::StaticRole::Mgmt,
            ),
            (OTHER.into(), other.clone(), crate::config::StaticRole::Mgmt),
        ]);
        let mut config = test_config(Some(url), auth, false);
        config.outbound = OutboundPolicy::plaintext_allowed()
            .with_bundle_pem(pki.ca_pem().as_bytes())
            .unwrap();
        let state = AppState::new(config).await.unwrap();
        state.inference.set_enabled(false);
        Some((state, tenant, other))
    }

    async fn apply(
        state: &AppState,
        tenant: &str,
        name: &str,
        stub: &Stub,
        cred: Option<&std::path::Path>,
    ) {
        let cred = cred.map_or(String::new(), |path| {
            let json = serde_json::to_string(&path.to_string_lossy()).unwrap();
            format!("  credentialRef: {{file: {json}}}\n")
        });
        let yaml = format!(
            "apiVersion: munarium.ioka.io/v1\nkind: ProviderConfig\nmetadata: {{name: {name}}}\n\
             spec:\n  provider: openai-compatible\n  endpoint: {}\n{cred}  models: {{embed: [stub-embed]}}\n  \
             inference: {{embedDimensions: 768}}\n  budgets: {{dailyTotalTokens: 5000}}\n",
            stub.url()
        );
        state.providers.apply(tenant, &yaml).await.unwrap();
    }

    async fn request(
        state: &Arc<AppState>,
        path: &str,
        token: &str,
        view: bool,
        form: Option<&str>,
    ) -> (u16, String) {
        let mut req = Request::builder()
            .uri(path)
            .header(header::AUTHORIZATION, format!("Bearer {token}"));
        if view {
            req = req.header(VIEW_ONLY_HEADER, "1");
        }
        if form.is_some() {
            req = req
                .method("POST")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded");
        }
        let res = crate::rest::router(state.clone())
            .oneshot(req.body(Body::from(form.unwrap_or("").to_owned())).unwrap())
            .await
            .unwrap();
        let status = res.status().as_u16();
        let body = to_bytes(res.into_body(), usize::MAX).await.unwrap();
        (status, String::from_utf8(body.to_vec()).unwrap())
    }

    fn validate(case: &Case, rendered: &(u16, String)) {
        let failures = page_failures(case, rendered.0, &rendered.1);
        assert!(failures.is_empty(), "{failures:?}\n{}", rendered.1);
    }

    #[tokio::test]
    async fn pg_view_reads_stored_data_and_each_mgmt_load_runs_one_live_check() {
        let pki = RunPki::generate();
        let Some((state, tenant, other)) = pg_state(&pki).await else {
            return;
        };
        let pool = state.pg_pool().unwrap();
        let stub = stubs::inference(&pki, Transport::Plaintext, Condition::OldVersion).await;
        let dir = tempfile::Builder::new().prefix("s14-").tempdir().unwrap();
        let credential = dir.path().join("s18secretmarker-credential");
        std::fs::write(&credential, BEARER).unwrap();
        apply(&state, &tenant, "fixture", &stub, Some(&credential)).await;
        apply(&state, &other, "other-endpoint", &stub, None).await;
        let empty = request(&state, BINDINGS, TOKEN, false, None).await;
        validate(
            &Case::page(BINDINGS).expect(&["empty", "not-configured"]),
            &empty,
        );
        sqlx::query(
            "INSERT INTO inference_attempts
             (tenant_id, attempt_id, purpose, stage, provider_config, model, caller, estimate_units, outcome, latency_ms)
             VALUES ($1,'a','serving','embedding','fixture','own-attempt','s14',1,'succeeded',21),
                    ($2,'b','serving','embedding','fixture','other-attempt','s14',1,'failed',777)"
        ).bind(&tenant).bind(&other).execute(pool).await.unwrap();
        sqlx::query(
            "INSERT INTO inference_probes
             (tenant_id, probe_id, provider_config, config_hash, endpoint_fingerprint, passed, checks, probed_by)
             VALUES ($1,'a','fixture','historical','fingerprint',true,'[]','own-prober'),
                    ($2,'b','fixture','historical','fingerprint',true,'[]','other-prober')"
        ).bind(&tenant).bind(&other).execute(pool).await.unwrap();
        sqlx::query(
            "INSERT INTO collection_inference_bindings
             (tenant_id, collection_id, revision, state, provider_config, embedding, timeout_ms, updated_by)
             VALUES ($1,'own-collection',1,'enrolled','fixture','{\"model\":\"stub-embed\"}',1000,'s14'),
                    ($2,'other-collection',1,'bound','fixture','{\"model\":\"stub-embed\"}',1000,'s14')",
        )
        .bind(&tenant)
        .bind(&other)
        .execute(pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO collection_inference_binding_history
             (tenant_id,collection_id,revision,action,state,binding,actor)
             VALUES ($1,'own-collection',1,'enroll','enrolled','{}','own-actor')",
        )
        .bind(&tenant)
        .execute(pool)
        .await
        .unwrap();

        let list = request(&state, ENDPOINTS, TOKEN, false, None).await;
        validate(
            &Case::page(ENDPOINTS).expect(&["not-configured", "ok"]),
            &list,
        );
        assert!(list.1.contains("plain HTTP") && list.1.contains("own-prober"));
        assert!(!list.1.contains("other-endpoint"));
        assert!(!list.1.contains("other-prober"));
        let providers = request(&state, "/admin/providers", TOKEN, false, None).await;
        assert!(providers.1.contains(r#"href="/admin/inference/fixture""#));
        assert_eq!(
            request(
                &state,
                "/admin/inference/other-endpoint",
                TOKEN,
                false,
                None
            )
            .await
            .0,
            404
        );
        assert_eq!(request(&state, DETAIL, OTHER, false, None).await.0, 404);
        let bindings = request(&state, BINDINGS, TOKEN, false, None).await;
        validate(
            &Case::page(BINDINGS).expect(&["not-configured", "ok"]),
            &bindings,
        );
        assert!(
            bindings.1.contains("own-collection")
                && bindings.1.contains("own-actor")
                && bindings.1.contains("768")
        );
        assert!(!bindings.1.contains("other-collection"));

        let view = request(&state, DETAIL, TOKEN, true, None).await;
        validate(
            &Case::page(DETAIL).view().expect(&[
                "not-configured",
                "not-yet-available",
                "ok",
                "empty",
            ]),
            &view,
        );
        for expected in [
            "Live check needs the mgmt role",
            "plain HTTP",
            "present",
            "own-prober",
            "own-attempt",
            "21.0 ms",
        ] {
            assert!(view.1.contains(expected), "{expected}");
        }
        for hidden in [
            "other-attempt",
            "other-prober",
            "other-collection",
            "/fixture/check",
        ] {
            assert!(!view.1.contains(hidden), "{hidden}");
        }
        assert_eq!(stub.connections(), 0);
        assert!(stub.seen().is_empty());

        // S-06 supplies this operator context after sign-in. Exercise the
        // role itself as well as the router's view-only proxy header.
        let mut headers = HeaderMap::new();
        headers.insert(
            header::AUTHORIZATION,
            format!("Bearer {TOKEN}").parse().unwrap(),
        );
        let mut operator = admin_auth(&state, &headers).await.ok().unwrap();
        operator.operator = Some(crate::dashboard::Operator {
            issuer: "fixture-issuer".into(),
            subject: "fixture-viewer".into(),
            display: "Fixture Viewer".into(),
            role: crate::dashboard::ConsoleRole::View,
            sign_in: crate::dashboard::SignInKind::Proxy,
        });
        let response = detail_as(&state, &operator, "fixture").await;
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        assert!(String::from_utf8(body.to_vec())
            .unwrap()
            .contains("Live check needs the mgmt role"));
        assert_eq!(stub.connections(), 0);

        for expected in [2, 4] {
            let detail = request(&state, DETAIL, TOKEN, false, None).await;
            validate(
                &Case::page(DETAIL).expect(&["not-configured", "not-supported", "ok", "empty"]),
                &detail,
            );
            assert!(detail.1.contains("/readyz") && detail.1.contains("plain HTTP"));
            let seen = stub.seen();
            assert_eq!(seen.len(), expected);
            assert_eq!(seen[expected - 2].path, "/readyz");
            assert_eq!(seen[expected - 1].path, "/v1/models");
            assert!(seen[expected - 2]
                .headers
                .contains(&("authorization".into(), format!("Bearer {BEARER}"))));
        }
        let view_again = request(&state, DETAIL, TOKEN, true, None).await;
        assert!(view_again.1.contains("Live check needs the mgmt role"));
        assert_eq!(stub.seen().len(), 4);
        assert!(request(&state, ENDPOINTS, TOKEN, false, None)
            .await
            .1
            .contains("not offered"));
        assert_eq!(stub.seen().len(), 4);
        let count: i64 =
            sqlx::query_scalar("SELECT count(*) FROM console_actions WHERE tenant_id = $1")
                .bind(&tenant)
                .fetch_one(pool)
                .await
                .unwrap();
        assert_eq!(count, 0, "page reads do not create audit actions");
    }

    #[tokio::test]
    async fn pg_status_states_render_through_the_page_harness() {
        let pki = RunPki::generate();
        let Some((state, tenant, _)) = pg_state(&pki).await else {
            return;
        };
        state.inference.set_enabled(true);
        let empty = request(&state, ENDPOINTS, TOKEN, false, None).await;
        validate(&Case::page(ENDPOINTS).expect(&["empty"]), &empty);
        for (transport, http_status, marker, text) in [
            (Transport::Tls, 200, "ok", "stub-version"),
            (Transport::Tls, 401, "refused", "service_auth_required"),
            (Transport::Tls, 503, "error", "backend_not_ready"),
            (Transport::Tls, 500, "error", "unsuccessful reply"),
            (
                Transport::UntrustedCertificate,
                200,
                "unreachable",
                "certificate not trusted",
            ),
            (
                Transport::NameMismatch,
                200,
                "unreachable",
                "certificate name mismatch",
            ),
            (
                Transport::Expired,
                200,
                "unreachable",
                "certificate expired",
            ),
            (
                Transport::NotYetValid,
                200,
                "unreachable",
                "certificate not yet valid",
            ),
            (
                Transport::PlaintextBehindHttps,
                200,
                "unreachable",
                "TLS handshake failed",
            ),
        ] {
            let stub = stubs::inference(&pki, transport, Condition::Healthy).await;
            let reply = match http_status {
                200 => stubs::ready_report("stub-version"),
                503 => json!({"code":"backend_not_ready"}),
                _ => json!({}),
            };
            stub.set("GET", "/readyz", Reply::Json(http_status, reply));
            apply(&state, &tenant, "fixture", &stub, None).await;
            let detail = request(&state, DETAIL, TOKEN, false, None).await;
            let expected = match marker {
                "ok" => &["empty", "ok"][..],
                "refused" => &["empty", "ok", "refused"][..],
                "unreachable" => &["empty", "ok", "unreachable"][..],
                _ => &["empty", "ok", "error"][..],
            };
            validate(&Case::page(DETAIL).expect(expected), &detail);
            assert!(detail.1.contains(text), "{detail:#?}");
            if marker == "unreachable" {
                assert!(stub.connections() > 0);
                assert!(stub.seen().is_empty());
            }
        }

        let stub = stubs::inference(&pki, Transport::Tls, Condition::Healthy).await;
        apply(&state, &tenant, "fixture", &stub, None).await;
        for (reply, message) in [
            (
                Reply::Json(200, json!({"status":"ready","stages":[]})),
                "did not report ready",
            ),
            (
                Reply::Empty,
                "readiness is unverified (readiness_not_reported)",
            ),
        ] {
            stub.set("GET", "/readyz", reply);
            let detail = request(&state, DETAIL, TOKEN, false, None).await;
            validate(
                &Case::page(DETAIL).expect(&["empty", "ok", "error"]),
                &detail,
            );
            assert!(detail.1.contains(message));
            assert!(!detail.1.contains("backend_not_ready"));
        }

        let plaintext = stubs::inference(&pki, Transport::Plaintext, Condition::Healthy).await;
        apply(&state, &tenant, "fixture", &plaintext, None).await;
        // Model a saved endpoint after the replica changes its outbound policy.
        let mut config = state.config.clone();
        config.outbound = OutboundPolicy::required();
        let required = AppState::new(config).await.unwrap();
        required.inference.set_enabled(true);
        let detail = request(&required, DETAIL, TOKEN, false, None).await;
        validate(
            &Case::page(DETAIL).expect(&["empty", "ok", "unreachable"]),
            &detail,
        );
        assert!(detail.1.contains("plaintext refused"));
        assert_eq!(plaintext.connections(), 0);
        assert!(plaintext.seen().is_empty());
    }

    fn field<'a>(html: &'a str, name: &str) -> &'a str {
        html.split_once(&format!("name=\"{name}\" value=\""))
            .unwrap()
            .1
            .split_once('"')
            .unwrap()
            .0
    }

    #[tokio::test]
    async fn pg_console_actions_enforce_role_csrf_and_current_review_and_record_outcomes() {
        let pki = RunPki::generate();
        let Some((state, tenant, _)) = pg_state(&pki).await else {
            return;
        };
        state.inference.set_enabled(true);
        let stub = stubs::inference(&pki, Transport::Plaintext, Condition::OldVersion).await;
        apply(&state, &tenant, "fixture", &stub, None).await;
        let view = request(&state, PROBE_PATH, TOKEN, true, None).await;
        validate(&Case::page(PROBE_PATH).view().expect(&["ok"]), &view);
        assert!(view.1.contains("Review probe: fixture"));
        assert!(view.1.contains("Requests sent to the endpoint"));
        assert!(!view.1.contains("<form") && !view.1.contains("name=\"_csrf\""));
        let review = request(&state, PROBE_PATH, TOKEN, false, None).await;
        validate(&Case::page(PROBE_PATH).expect(&["ok"]), &review);
        assert!(stub.seen().is_empty());
        let form = format!(
            "_csrf={}&plan={}",
            field(&review.1, "_csrf"),
            field(&review.1, "plan")
        );
        assert_eq!(
            request(&state, PROBE_PATH, TOKEN, true, Some(&form))
                .await
                .0,
            403
        );
        assert_eq!(
            request(
                &state,
                PROBE_PATH,
                TOKEN,
                false,
                Some("_csrf=wrong&plan=wrong")
            )
            .await
            .0,
            403
        );
        assert_eq!(
            request(
                &state,
                "/admin/inference/fixture/check",
                TOKEN,
                false,
                Some("_csrf=wrong")
            )
            .await
            .0,
            403
        );
        assert!(stub.seen().is_empty());

        let replacement = stubs::inference(&pki, Transport::Plaintext, Condition::OldVersion).await;
        apply(&state, &tenant, "fixture", &replacement, None).await;
        assert_eq!(
            request(&state, PROBE_PATH, TOKEN, false, Some(&form))
                .await
                .0,
            409
        );
        assert!(replacement.seen().is_empty());
        let csrf = field(&review.1, "_csrf");
        let checked = request(
            &state,
            "/admin/inference/fixture/check",
            TOKEN,
            false,
            Some(&format!("_csrf={csrf}")),
        )
        .await;
        validate(
            &Case::page("/admin/inference/fixture/check").expect(&["not-supported", "ok"]),
            &checked,
        );
        assert!(checked.1.contains("mmctl inference status"));
        assert_eq!(replacement.seen().len(), 2);

        replacement.set(
            "GET",
            "/v1/models",
            Reply::Json(
                200,
                json!({"data":[
                    {"id":"stub-embed","stage":"embedding","retrieval_model":true,"dimensions":768}
                ]}),
            ),
        );
        replacement.set("POST", "/v1/embeddings", Reply::Json(200, json!({
            "data":[{"index":0,"embedding":vec![0.0_f32;768]},{"index":1,"embedding":vec![0.0_f32;768]}],
            "usage":{"prompt_tokens":12,"total_tokens":12}
        })));
        let review = request(&state, PROBE_PATH, TOKEN, false, None).await;
        let form = format!(
            "_csrf={}&plan={}",
            field(&review.1, "_csrf"),
            field(&review.1, "plan")
        );
        let result = request(&state, PROBE_PATH, TOKEN, false, Some(&form)).await;
        validate(&Case::page(PROBE_PATH), &result);
        assert!(
            result.1.contains("mmctl inference probe") && result.1.contains("Probe passed."),
            "{result:?}"
        );
        assert!(replacement
            .seen()
            .iter()
            .any(|call| call.method == "POST" && call.path == "/v1/embeddings"));
        let rows: Vec<(String, String, Option<String>)> = sqlx::query_as(
            "SELECT action, outcome, refusal_code FROM console_actions
              WHERE tenant_id = $1 AND product = 'inference' AND target = 'fixture' ORDER BY at, id"
        ).bind(&tenant).fetch_all(state.pg_pool().unwrap()).await.unwrap();
        assert_eq!(
            rows,
            [
                (
                    "inference.probe".into(),
                    "refused".into(),
                    Some("view-only".into())
                ),
                (
                    "inference.probe".into(),
                    "refused".into(),
                    Some("csrf".into())
                ),
                (
                    "inference.check".into(),
                    "refused".into(),
                    Some("csrf".into())
                ),
                (
                    "inference.probe".into(),
                    "refused".into(),
                    Some("stale-plan".into())
                ),
                ("inference.check".into(), "ok".into(), None),
                ("inference.probe".into(), "ok".into(), None),
            ]
        );
    }

    #[tokio::test]
    async fn pg_endpoint_named_bindings_has_its_own_detail_page() {
        let pki = RunPki::generate();
        let Some((state, tenant, _)) = pg_state(&pki).await else {
            return;
        };
        let stub = stubs::inference(&pki, Transport::Plaintext, Condition::OldVersion).await;
        apply(&state, &tenant, "bindings", &stub, None).await;
        let list = request(&state, ENDPOINTS, TOKEN, true, None).await;
        assert!(list
            .1
            .contains(r#"href="/admin/inference/%62indings">bindings</a>"#));
        let detail = request(&state, "/admin/inference/%62indings", TOKEN, true, None).await;
        assert_eq!(detail.0, 200);
        assert!(detail.1.contains("<h1>Inference endpoint: bindings</h1>"));
        let tab = request(&state, BINDINGS, TOKEN, true, None).await;
        assert_eq!(tab.0, 200);
        assert!(tab.1.contains("<h1>Inference bindings</h1>"));
    }

    #[tokio::test]
    async fn pg_check_and_probe_refuse_another_tenants_endpoint() {
        let pki = RunPki::generate();
        let Some((state, tenant, other)) = pg_state(&pki).await else {
            return;
        };
        state.inference.set_enabled(true);
        let stub = stubs::inference(&pki, Transport::Plaintext, Condition::OldVersion).await;
        apply(&state, &tenant, "fixture", &stub, None).await;
        apply(&state, &other, "other-endpoint", &stub, None).await;
        let review = request(&state, PROBE_PATH, TOKEN, false, None).await;
        let form = format!(
            "_csrf={}&plan={}",
            field(&review.1, "_csrf"),
            field(&review.1, "plan")
        );
        for action in ["check", "probe"] {
            let path = format!("/admin/inference/other-endpoint/{action}");
            let (status, body) = request(&state, &path, TOKEN, false, Some(&form)).await;
            assert_eq!(status, 404, "{action}");
            assert!(!body.contains("other-endpoint"));
        }
        assert_eq!(stub.connections(), 0);
        assert!(stub.seen().is_empty());
        let rows: Vec<(String, Option<String>, Option<String>)> = sqlx::query_as(
            "SELECT action, target, refusal_code FROM console_actions
              WHERE tenant_id = $1 OR tenant_id = $2 ORDER BY action",
        )
        .bind(&tenant)
        .bind(&other)
        .fetch_all(state.pg_pool().unwrap())
        .await
        .unwrap();
        assert_eq!(
            rows,
            [
                ("inference.check".into(), None, Some("not-found".into())),
                ("inference.probe".into(), None, Some("not-found".into())),
            ]
        );
    }
}

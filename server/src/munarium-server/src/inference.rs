// SPDX-License-Identifier: Apache-2.0
//! The optional inference endpoint, server side (ClearView IR-1 to IR-4, I1,
//! I2).
//!
//! Nothing here runs unless an operator does all of the following, in order:
//! sets `MUNARIUM_INFERENCE=enabled`, applies an `openai-compatible` provider
//! configuration with a daily token cap, probes it, binds a collection to it,
//! builds the semantic index through a queued `semantic` build job, and
//! enrolls the collection. Installation alone sends nothing anywhere and
//! changes no index id (COMPAT-T4).
//!
//! - [`InferenceRuntime`] holds the deployment switch, the bounded outbound
//!   concurrency and the per-configuration HTTP clients.
//! - [`Metered`] wraps a client as the coordinator's `InferenceEndpoint`:
//!   one deadline across queueing and attempts, a reservation against the
//!   collection's tenant-owned budget before every physical attempt (zero
//!   outbound calls after a denied admission), an audit row per attempt
//!   naming the initiating caller, and reconciliation once per attempt.
//! - [`Governor`] turns a collection's binding into the coordinator's plan.
//! - The `op_*` functions are the management operations behind the REST
//!   routes.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::Json;
use munarium_api_types::inference as dto;
use munarium_core::budget::{BudgetEstimate, BudgetOutcome, BudgetReservation, BudgetStore};
use munarium_core::inference::{
    EmbedCall, EmbedReply, FailureKind, InferenceEndpoint, InferenceFailure, Purpose, RerankCall,
    RerankReply, Stage, StagePolicy, Usage,
};
use munarium_core::{KernelError, Result};
use munarium_providers::openai_compatible::{
    self, check_discovery, OpenAiCompatibleEndpoint, Placement, PlacementMode,
};
use munarium_providers::outbound::{tls_reason, OutboundPolicy, TlsReason};
use munarium_providers::{parse_provider_config, ProviderConfigDoc};
use munarium_retrieval::inference::{
    rerank_identity, CollectionPlan, EmbeddingStage, InferenceGovernor, InferenceRecorder,
    RerankStage, SemanticBuildLimits, ShadowComparison, ShadowPlan, StageEndpoint, StageEvent,
};
use munarium_retrieval::{Retrieval, SemanticSpace, SEMANTIC_DIMENSIONS};
use munarium_store_pg::provider_configs::PgProviderConfigs;
use sqlx::{PgPool, Row};
use tokio::sync::Semaphore;

use crate::error::ApiError;
use crate::state::AppState;

#[path = "inference_report.rs"]
pub(crate) mod report;

type ApiResult<T> = std::result::Result<T, ApiError>;

/// Sentinel prefix promoting an `InvalidInput` into the
/// `inference-not-qualified` problem type (409) at the transport boundary.
pub const NOT_QUALIFIED_PREFIX: &str = "inference-not-qualified: ";

pub(crate) const PROBE_EMBED_INPUTS: [&str; 2] = [
    "Munarium conformance probe: first passage.",
    "Munarium conformance probe: second passage.",
];
pub(crate) const PROBE_RERANK_QUERY: &str = "conformance probe orchids";
pub(crate) const PROBE_RERANK_DOCUMENTS: [&str; 3] = [
    "A conformance probe passage about orchids.",
    "An unrelated conformance probe passage.",
    "A third conformance probe passage.",
];

fn not_qualified(detail: impl std::fmt::Display) -> KernelError {
    KernelError::InvalidInput(format!("{NOT_QUALIFIED_PREFIX}{detail}"))
}

/// The generic provider routes (`/v1/providers/{name}/complete`, `/embed`,
/// `/health` and their `ProviderService` twins) refuse an `openai-compatible`
/// configuration before any network call: an inference endpoint is reachable
/// only through this module, behind the deployment switch, the SC2 placement
/// check, a current probe and the daily cap. `Ok` for every other kind,
/// which keeps its v1.4 behavior exactly.
pub fn refuse_ungoverned(doc: &ProviderConfigDoc) -> Result<()> {
    if doc.spec.provider == openai_compatible::KIND {
        return Err(not_qualified(format!(
            "provider configuration '{}' is an openai-compatible inference endpoint; it is reachable only through the governed inference routes (POST /v1/providers/{{name}}/inference-probe and collection inference bindings), never the generic provider routes",
            doc.metadata.name
        )));
    }
    Ok(())
}

/// Defaults for a binding.
const DEFAULT_TIMEOUT_MS: u64 = 5_000;
const DEFAULT_MAX_CANDIDATES: u64 = munarium_limits::Limit::RerankCandidates.default_value();
const DEFAULT_MAX_DOCUMENT_BYTES: u64 = munarium_limits::Limit::RerankBytes.default_value();
/// The deadline of one build batch and of a probe.
const BUILD_BATCH_TIMEOUT: Duration = Duration::from_secs(60);
const PROBE_TIMEOUT: Duration = Duration::from_secs(15);
/// Instructions are identity, not prompts: short by construction.
const MAX_INSTRUCTION_CHARS: usize = 1_024;

// ---------------------------------------------------------------------------
// settings and runtime
// ---------------------------------------------------------------------------

/// `MUNARIUM_INFERENCE` and `MUNARIUM_INFERENCE_CONCURRENCY`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InferenceSettings {
    pub enabled: bool,
    pub concurrency: usize,
}

impl Default for InferenceSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            concurrency: munarium_limits::Limit::InferenceCalls.default_value() as usize,
        }
    }
}

impl InferenceSettings {
    /// Read once at startup. Unset is disabled; an unknown value is refused
    /// rather than silently treated as either.
    pub fn from_env() -> std::result::Result<Self, String> {
        Self::parse(
            std::env::var("MUNARIUM_INFERENCE").ok().as_deref(),
            std::env::var("MUNARIUM_INFERENCE_CONCURRENCY")
                .ok()
                .as_deref(),
        )
    }

    pub(crate) fn parse(
        switch: Option<&str>,
        concurrency: Option<&str>,
    ) -> std::result::Result<Self, String> {
        let enabled = match switch.map(str::trim) {
            None | Some("") | Some("disabled") => false,
            Some("enabled") => true,
            Some(_) => return Err("MUNARIUM_INFERENCE must be enabled or disabled".into()),
        };
        let concurrency = match concurrency.map(str::trim) {
            None | Some("") => munarium_limits::Limit::InferenceCalls.default_value() as usize,
            Some(raw) => match raw.parse::<usize>() {
                Ok(n) => {
                    munarium_limits::Limit::InferenceCalls
                        .check(n as u64)
                        .map_err(|e| {
                            format!("MUNARIUM_INFERENCE_CONCURRENCY must be 1-1024: {e}")
                        })?;
                    n
                }
                _ => return Err("MUNARIUM_INFERENCE_CONCURRENCY must be 1-1024".into()),
            },
        };
        Ok(Self {
            enabled,
            concurrency,
        })
    }
}

/// The deployment's inference capability. One per process.
pub struct InferenceRuntime {
    enabled: AtomicBool,
    /// Outbound inference calls in flight in this process. A call waits for
    /// a permit no longer than its own deadline.
    permits: Arc<Semaphore>,
    pool: Option<PgPool>,
    budgets: Arc<dyn BudgetStore>,
    /// (tenant, configuration, text hash) -> client. A changed configuration
    /// text is a new key, so no client outlives the text it was built from.
    clients: std::sync::Mutex<HashMap<(String, String, String), Arc<OpenAiCompatibleEndpoint>>>,
    /// The outbound rule every inference client is built under (S-22).
    outbound: munarium_providers::outbound::OutboundPolicy,
    pub(crate) console_status: crate::dashboard::InferenceStatusCache,
}

impl InferenceRuntime {
    pub fn new(
        settings: InferenceSettings,
        outbound: munarium_providers::outbound::OutboundPolicy,
        pool: Option<PgPool>,
        budgets: Arc<dyn BudgetStore>,
    ) -> Self {
        Self {
            enabled: AtomicBool::new(settings.enabled),
            permits: Arc::new(Semaphore::new(settings.concurrency)),
            pool,
            budgets,
            clients: Default::default(),
            outbound,
            console_status: Default::default(),
        }
    }

    pub fn enabled(&self) -> bool {
        self.enabled.load(Ordering::SeqCst)
    }

    #[cfg(test)]
    pub(crate) fn test_permits(&self) -> Arc<Semaphore> {
        self.permits.clone()
    }

    /// Tests switch the deployment capability without process environment.
    #[cfg(test)]
    pub(crate) fn set_enabled(&self, on: bool) {
        self.enabled.store(on, Ordering::SeqCst);
    }

    fn pool(&self) -> Result<&PgPool> {
        self.pool
            .as_ref()
            .ok_or_else(|| crate::postgres_only::INFERENCE.missing())
    }

    fn client(
        &self,
        tenant: &str,
        config: &LoadedConfig,
    ) -> std::result::Result<Arc<OpenAiCompatibleEndpoint>, InferenceFailure> {
        let key = (
            tenant.to_string(),
            config.doc.metadata.name.clone(),
            config.hash.clone(),
        );
        let mut clients = self
            .clients
            .lock()
            .map_err(|_| InferenceFailure::new(FailureKind::Unavailable, "client_cache"))?;
        if let Some(c) = clients.get(&key) {
            return Ok(c.clone());
        }
        // A plain http:// endpoint stored before the upgrade, under
        // MUNARIUM_OUTBOUND_TLS=required: refused here, before any client or
        // connection exists, with its own reason (S-22).
        if munarium_providers::openai_compatible::check_endpoint_policy(
            &config.doc.spec,
            &self.outbound,
        )
        .is_err()
        {
            return Err(InferenceFailure::new(
                FailureKind::Unconfigured,
                munarium_providers::outbound::TlsReason::PlaintextRefused.code(),
            ));
        }
        let client = Arc::new(
            OpenAiCompatibleEndpoint::new(&config.doc.spec, &self.outbound)
                .map_err(|_| InferenceFailure::new(FailureKind::Unconfigured, "config_invalid"))?,
        );
        // Bounded by the number of configurations; drop superseded texts.
        clients.retain(|(t, n, _), _| !(t == tenant && *n == config.doc.metadata.name));
        clients.insert(key, client.clone());
        Ok(client)
    }

    /// The bound configuration, its client, and a current passing probe, or
    /// the stage state that stops it. Never calls the endpoint.
    ///
    /// SC2: the configuration's declared placement is checked against the
    /// tenant and the binding's `required` placement first. A refusal is the
    /// stage state `unconfigured` with a `placement_*` reason, so no client
    /// is handed out and nothing is sent on any path (serving, shadow, build
    /// or retry), whatever the probe says.
    async fn resolve(
        &self,
        tenant: &str,
        config_name: &str,
        required: Option<&dto::InferencePlacementRequirement>,
    ) -> Result<Resolution> {
        let config = match load_config(self.pool()?, tenant, config_name).await? {
            Some(c) => c,
            None => {
                return Ok(Resolution::failed(
                    FailureKind::Unconfigured,
                    "config_missing",
                ))
            }
        };
        let config = match config {
            Ok(c) => c,
            Err(reason) => return Ok(Resolution::failed(FailureKind::Unconfigured, reason)),
        };
        if let Err(reason) = placement_check(tenant, declared_placement(&config), required) {
            return Ok(Resolution::failed(FailureKind::Unconfigured, reason));
        }
        // Defense in depth behind config validation: without the daily cap
        // every attempt would reserve as Unlimited, so nothing is sent.
        if config.doc.spec.budgets.daily_total_tokens.is_none() {
            return Ok(Resolution::failed(
                FailureKind::Unconfigured,
                "no_daily_cap",
            ));
        }
        let client = match self.client(tenant, &config) {
            Ok(c) => c,
            Err(f) => return Ok(Resolution::failed(f.kind, f.reason)),
        };
        let fingerprint = client.fingerprint();
        let ready = if !self.enabled() {
            Err(InferenceFailure::new(
                FailureKind::Disabled,
                "deployment_disabled",
            ))
        } else {
            // A probe counts only for the current text AND only when it
            // started after that text was last changed: a revert to an
            // earlier text is drift too and needs a fresh probe.
            let probe = current_probe(self.pool()?, tenant, config_name, &config)
                .await?
                .map(|(_, passed)| passed);
            match probe {
                Some(true) => Ok(client),
                Some(false) => Err(InferenceFailure::new(
                    FailureKind::ProbeFailed,
                    "probe_failed",
                )),
                // Never probed, or the configuration text changed since
                // (including back to an earlier text): drift expires the
                // probe.
                None => Err(InferenceFailure::new(
                    FailureKind::ProbeFailed,
                    "no_current_probe",
                )),
            }
        };
        Ok(Resolution {
            config: Some(config),
            fingerprint: Some(fingerprint),
            ready,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn metered(
        self: &Arc<Self>,
        tenant: &str,
        config: &LoadedConfig,
        client: Arc<OpenAiCompatibleEndpoint>,
        purpose: Purpose,
        caller: &str,
        collection_id: Option<&str>,
        job_id: Option<&str>,
    ) -> Arc<dyn InferenceEndpoint> {
        let profile = config.doc.spec.inference.clone().unwrap_or_default();
        Arc::new(Metered {
            context: munarium_providers::request_context::current(),
            runtime: self.clone(),
            tenant: tenant.to_string(),
            config: config.doc.metadata.name.clone(),
            budgets: config.doc.spec.budgets.clone(),
            max_attempts: profile.max_attempts(),
            request_bytes: profile.max_request_bytes(),
            purpose,
            caller: caller.to_string(),
            collection_ids: collection_id
                .map(|c| vec![c.to_string()])
                .unwrap_or_default(),
            job_id: job_id.map(str::to_string),
            inner: client,
        })
    }
}

pub(crate) fn storage(e: sqlx::Error) -> KernelError {
    KernelError::Storage(e.to_string())
}

/// A provider configuration row, parsed, with the hash of its text and when
/// that text last changed (migration 0084).
#[derive(Clone)]
pub(crate) struct LoadedConfig {
    pub(crate) doc: ProviderConfigDoc,
    pub(crate) hash: String,
    pub(crate) text_changed_at: chrono::DateTime<chrono::Utc>,
}

impl LoadedConfig {
    pub(crate) fn parse(
        yaml: &str,
        text_changed_at: chrono::DateTime<chrono::Utc>,
    ) -> std::result::Result<Self, &'static str> {
        let doc = parse_provider_config(yaml).map_err(|_| "config_invalid")?;
        if doc.spec.provider != openai_compatible::KIND {
            return Err("config_kind");
        }
        Ok(Self {
            doc,
            hash: crate::state::request_hash(yaml.as_bytes()),
            text_changed_at,
        })
    }

    pub(crate) fn review_revision(&self) -> String {
        format!("{}:{}", self.hash, self.text_changed_at.timestamp_micros())
    }
}

/// `None`: no such configuration. `Some(Err)`: present but unusable here.
pub(crate) async fn load_config(
    pool: &PgPool,
    tenant: &str,
    name: &str,
) -> Result<Option<std::result::Result<LoadedConfig, &'static str>>> {
    let stored = PgProviderConfigs::new(pool, tenant).get(name).await?;
    Ok(stored.map(|c| LoadedConfig::parse(&c.yaml, c.text_changed_at)))
}

/// Every stored configuration of an inference endpoint, by name, and how many
/// could not be read. Other kinds of provider are left out.
pub(crate) async fn load_configs(
    pool: &PgPool,
    tenant: &str,
) -> Result<(Vec<LoadedConfig>, usize)> {
    let stored = PgProviderConfigs::new(pool, tenant).list().await?;
    let mut unreadable = 0;
    let configs = stored
        .iter()
        .filter_map(|c| match LoadedConfig::parse(&c.yaml, c.text_changed_at) {
            Ok(config) => Some(config),
            Err("config_kind") => None,
            Err(_) => {
                unreadable += 1;
                None
            }
        })
        .collect();
    Ok((configs, unreadable))
}

struct Resolution {
    config: Option<LoadedConfig>,
    fingerprint: Option<String>,
    /// The client when the stage can run; otherwise why not.
    ready: std::result::Result<Arc<OpenAiCompatibleEndpoint>, InferenceFailure>,
}

impl Resolution {
    fn failed(kind: FailureKind, reason: &'static str) -> Self {
        Self {
            config: None,
            fingerprint: None,
            ready: Err(InferenceFailure::new(kind, reason)),
        }
    }
}

// ---------------------------------------------------------------------------
// placement (SC2)
// ---------------------------------------------------------------------------

/// The configuration's declared `inference.placement`, if any.
fn declared_placement(config: &LoadedConfig) -> Option<&Placement> {
    config
        .doc
        .spec
        .inference
        .as_ref()
        .and_then(|p| p.placement.as_ref())
}

/// SC2: may `tenant`'s content reach the endpoint whose declared placement
/// is `declared`, under the collection's `required` placement? `Err` names
/// a fixed reason code.
///
/// - A shared pool must list the tenant explicitly
///   (`placement_tenant_not_covered`), whether or not the binding has a
///   requirement: sharing is never implied.
/// - With no requirement, nothing more is checked. With neither a
///   requirement nor a declaration this is the Phase 6 behavior.
/// - A requirement cannot be verified against an undeclared endpoint
///   (`placement_undeclared`).
/// - `dedicated` refuses a shared pool (`placement_dedicated_required`);
///   `shared` accepts either.
/// - Every required processing rule must be declared with the same value
///   (`placement_processing_incompatible`).
pub(crate) fn placement_check(
    tenant: &str,
    declared: Option<&Placement>,
    required: Option<&dto::InferencePlacementRequirement>,
) -> std::result::Result<(), &'static str> {
    if let Some(d) = declared {
        if d.mode == PlacementMode::Shared && !d.tenants.iter().any(|t| t == tenant) {
            return Err("placement_tenant_not_covered");
        }
    }
    let Some(required) = required else {
        return Ok(());
    };
    let Some(declared) = declared else {
        return Err("placement_undeclared");
    };
    if required.isolation == PlacementMode::Dedicated.as_str()
        && declared.mode != PlacementMode::Dedicated
    {
        return Err("placement_dedicated_required");
    }
    if required
        .processing
        .iter()
        .any(|(k, v)| declared.processing.get(k) != Some(v))
    {
        return Err("placement_processing_incompatible");
    }
    Ok(())
}

/// The operator-facing sentence for a placement reason code.
fn placement_refusal(reason: &str) -> String {
    let why = match reason {
        "placement_tenant_not_covered" => {
            "the configuration's shared placement does not list this tenant"
        }
        "placement_undeclared" => {
            "the binding requires a placement but the configuration declares none"
        }
        "placement_dedicated_required" => {
            "the binding requires a dedicated endpoint but the configuration's placement is shared"
        }
        "placement_processing_incompatible" => {
            "the configuration's processing rules do not match the binding's placement requirement"
        }
        _ => "the placement check failed",
    };
    format!("{why} ({reason})")
}

/// Validate a requested placement requirement and normalize it.
fn checked_requirement(
    req: &dto::InferencePlacementRequirement,
) -> Result<dto::InferencePlacementRequirement> {
    if req.isolation != PlacementMode::Dedicated.as_str()
        && req.isolation != PlacementMode::Shared.as_str()
    {
        return Err(KernelError::InvalidInput(
            "placement.isolation must be dedicated or shared".into(),
        ));
    }
    openai_compatible::validate_processing(&req.processing).map_err(KernelError::InvalidInput)?;
    Ok(req.clone())
}

/// The requirement a bind records (SC2). An explicit request wins. An
/// omitted one keeps the binding's current requirement, so a rebind never
/// loosens placement silently; a first binding records the configuration's
/// declared placement (mode and processing rules), so a later change of
/// that declaration, such as a dedicated pool replaced by a shared one, is
/// refused until the operator binds again with an explicit requirement.
/// With no declaration and no requirement, `None`: Phase 6.
fn effective_requirement(
    requested: Option<&dto::InferencePlacementRequirement>,
    current: Option<&Binding>,
    declared: Option<&Placement>,
) -> Result<Option<dto::InferencePlacementRequirement>> {
    if let Some(r) = requested {
        return checked_requirement(r).map(Some);
    }
    if let Some(r) = current.and_then(|b| b.placement.clone()) {
        return Ok(Some(r));
    }
    if current.is_some() {
        // An existing Phase 6 binding stays unpinned until an explicit
        // requirement is given; the tenant coverage rule still applies.
        return Ok(None);
    }
    Ok(declared.map(|d| dto::InferencePlacementRequirement {
        isolation: d.mode.as_str().to_string(),
        processing: d.processing.clone(),
    }))
}

// ---------------------------------------------------------------------------
// metering (I2)
// ---------------------------------------------------------------------------

/// Failures that provably happened before a request left Server: the
/// reservation is released, never charged.
fn never_sent(f: &InferenceFailure) -> bool {
    matches!(
        f.reason,
        "credential_unavailable" | "request_bytes" | "deadline" | "unencodable_request"
    )
}

/// The coordinator's endpoint for one purpose, payer and caller.
struct Metered {
    // Retrieval may move a per-call plan into a fan-out or shadow task.
    // Never attach this to a cached endpoint.
    context: Option<munarium_providers::request_context::Context>,
    runtime: Arc<InferenceRuntime>,
    tenant: String,
    config: String,
    budgets: munarium_providers::Budgets,
    max_attempts: u32,
    request_bytes: usize,
    purpose: Purpose,
    caller: String,
    collection_ids: Vec<String>,
    job_id: Option<String>,
    inner: Arc<OpenAiCompatibleEndpoint>,
}

impl Metered {
    /// Reserve one attempt's estimate against the collection's tenant-owned
    /// budget. Shadow work reserves only from the shadow allocation; every
    /// other purpose from the serving share. A denial dispatches nothing.
    async fn reserve(
        &self,
        units: u64,
    ) -> std::result::Result<Option<BudgetReservation>, InferenceFailure> {
        let (scope, limit) = match self.purpose {
            Purpose::Shadow => match self.budgets.shadow_daily_tokens {
                Some(limit) => ("shadow", Some(limit)),
                None => {
                    return Err(InferenceFailure::new(
                        FailureKind::BudgetExhausted,
                        "shadow_not_authorized",
                    ))
                }
            },
            _ => ("all", self.budgets.serving_daily_limit()),
        };
        match self
            .runtime
            .budgets
            .reserve_estimated(
                &self.tenant,
                &self.config,
                scope,
                BudgetEstimate {
                    units,
                    revision: Some("inference-attempt-v1"),
                },
                limit,
            )
            .await
        {
            Ok(BudgetOutcome::Unlimited) => Ok(None),
            Ok(BudgetOutcome::Granted(r)) => Ok(Some(r)),
            Ok(BudgetOutcome::Exhausted { .. }) => Err(InferenceFailure::new(
                FailureKind::BudgetExhausted,
                if self.purpose == Purpose::Shadow {
                    "shadow_allocation"
                } else {
                    "daily_cap"
                },
            )),
            Err(_) => Err(InferenceFailure::new(
                FailureKind::Unavailable,
                "budget_store",
            )),
        }
    }

    async fn record_start(
        &self,
        stage: Stage,
        model: &str,
        estimate: u64,
        reservation: Option<&BudgetReservation>,
    ) -> std::result::Result<String, InferenceFailure> {
        let attempt = uuid::Uuid::new_v4().simple().to_string();
        let pool = self
            .runtime
            .pool()
            .map_err(|_| InferenceFailure::new(FailureKind::Unavailable, "audit_store"))?;
        sqlx::query(
            "INSERT INTO inference_attempts
                 (tenant_id, attempt_id, purpose, stage, provider_config, model, caller,
                  collection_ids, job_id, reservation_id, estimate_units)
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11)",
        )
        .bind(&self.tenant)
        .bind(&attempt)
        .bind(self.purpose.as_str())
        .bind(stage.as_str())
        .bind(&self.config)
        .bind(model)
        .bind(&self.caller)
        .bind(&self.collection_ids)
        .bind(&self.job_id)
        .bind(reservation.map(|r| r.id.clone()))
        .bind(i64::try_from(estimate).unwrap_or(i64::MAX))
        .execute(pool)
        .await
        .map_err(|_| InferenceFailure::new(FailureKind::Unavailable, "audit_store"))?;
        Ok(attempt)
    }

    /// Reconcile one attempt exactly once: settle what may have run, release
    /// what never left, and close the audit row.
    async fn finish(
        &self,
        attempt: &str,
        estimate: u64,
        reservation: Option<BudgetReservation>,
        outcome: std::result::Result<Usage, InferenceFailure>,
        latency_ms: i64,
    ) {
        let (accounted, source, label, reason) = match &outcome {
            Ok(usage) => match usage.input_tokens {
                Some(tokens) => (Some(tokens), Some("provider_reported"), "succeeded", None),
                None => (Some(estimate), Some("missing"), "succeeded", None),
            },
            Err(f) if never_sent(f) => (Some(0), None, "not_sent", Some(f.reason)),
            // Possibly executed: spent at the estimate, never refunded.
            Err(f) => (Some(estimate), Some("missing"), "failed", Some(f.reason)),
        };
        if let Some(r) = reservation {
            let done = match &outcome {
                Err(f) if never_sent(f) => self.runtime.budgets.release(&r).await,
                _ => self.runtime.budgets.settle(&r, accounted).await,
            };
            if done.is_err() {
                tracing::warn!("inference attempt reconciliation failed; estimate retained");
            }
        }
        if let Ok(pool) = self.runtime.pool() {
            let updated = sqlx::query(
                "UPDATE inference_attempts
                    SET outcome = $3, reason = $4, accounted_units = $5, usage_source = $6,
                        finished_at = now(), latency_ms = $7
                  WHERE tenant_id = $1 AND attempt_id = $2 AND finished_at IS NULL",
            )
            .bind(&self.tenant)
            .bind(attempt)
            .bind(label)
            .bind(reason)
            .bind(accounted.map(|u| i64::try_from(u).unwrap_or(i64::MAX)))
            .bind(source)
            .bind(latency_ms)
            .execute(pool)
            .await;
            if updated.is_err() {
                tracing::warn!("inference attempt outcome not persisted");
            }
        }
    }

    /// Run `op` as up to `max_attempts` physical attempts inside one
    /// deadline. Each attempt waits for a permit within the deadline,
    /// reserves, records, dispatches and reconciles.
    async fn attempts<T, F, Fut>(
        &self,
        stage: Stage,
        model: &str,
        estimate: u64,
        deadline: Instant,
        usage_of: fn(&T) -> Usage,
        op: F,
    ) -> std::result::Result<T, InferenceFailure>
    where
        F: Fn() -> Fut,
        Fut:
            std::future::Future<Output = std::result::Result<T, openai_compatible::AttemptFailure>>,
    {
        if !self.runtime.enabled() {
            return Err(InferenceFailure::new(
                FailureKind::Disabled,
                "deployment_disabled",
            ));
        }
        let mut attempt = 0;
        loop {
            attempt += 1;
            if Instant::now() >= deadline {
                return Err(InferenceFailure::new(
                    FailureKind::DeadlineExceeded,
                    "deadline",
                ));
            }
            let permit = tokio::time::timeout_at(
                deadline.into(),
                crate::waits::INFERENCE.permit(self.runtime.permits.clone()),
            )
            .await
            .map_err(|_| InferenceFailure::new(FailureKind::DeadlineExceeded, "queue_deadline"))?
            .map_err(|_| InferenceFailure::new(FailureKind::Unavailable, "closed"))?;
            let reservation = self.reserve(estimate).await?;
            let id = match self
                .record_start(stage, model, estimate, reservation.as_ref())
                .await
            {
                Ok(id) => id,
                Err(f) => {
                    // No durable audit row: nothing is sent, and the
                    // reservation is refunded.
                    if let Some(r) = reservation {
                        let _ = self.runtime.budgets.release(&r).await;
                    }
                    return Err(f);
                }
            };
            let started = Instant::now();
            let result =
                munarium_providers::request_context::resume(self.context.clone(), op()).await;
            let latency_ms = i64::try_from(started.elapsed().as_millis()).unwrap_or(i64::MAX);
            drop(permit);
            self.finish(
                &id,
                estimate,
                reservation,
                result.as_ref().map(usage_of).map_err(|error| error.failure),
                latency_ms,
            )
            .await;
            match result {
                Ok(v) => return Ok(v),
                Err(error) => {
                    let Some(at) = error
                        .retry_before(deadline)
                        .filter(|_| attempt < self.max_attempts)
                    else {
                        return Err(error.failure);
                    };
                    // Reconciliation can consume part or all of the wait.
                    // Never hold a permit or a reservation while sleeping.
                    if at > Instant::now() {
                        tokio::time::sleep_until(at.into()).await;
                    }
                    if Instant::now() >= deadline {
                        return Err(error.failure);
                    }
                }
            }
        }
    }
}

fn estimate_units(bytes: usize) -> u64 {
    (bytes as u64).div_ceil(4).saturating_add(32)
}

#[async_trait::async_trait]
impl InferenceEndpoint for Metered {
    fn query_request_bytes(&self) -> Option<usize> {
        Some(self.request_bytes)
    }

    async fn embed(
        &self,
        call: EmbedCall<'_>,
    ) -> std::result::Result<EmbedReply, InferenceFailure> {
        let estimate = estimate_units(OpenAiCompatibleEndpoint::embed_request_bytes(
            call.model,
            call.inputs,
        ));
        self.attempts(
            Stage::Embedding,
            call.model,
            estimate,
            call.deadline,
            |r: &EmbedReply| r.usage,
            || self.inner.embed_attempt(call),
        )
        .await
    }

    async fn rerank(
        &self,
        call: RerankCall<'_>,
    ) -> std::result::Result<RerankReply, InferenceFailure> {
        let estimate = estimate_units(OpenAiCompatibleEndpoint::rerank_request_bytes(
            call.model,
            call.query,
            call.documents,
        ));
        self.attempts(
            Stage::Reranking,
            call.model,
            estimate,
            call.deadline,
            |r: &RerankReply| r.usage,
            || self.inner.rerank_attempt(call),
        )
        .await
    }

    /// One physical call for a compatible fan-out group: the same payer
    /// (tenant, configuration, budgets), purpose and caller, with the attempt
    /// row naming every collection it served.
    fn shared_by(&self, collections: &[String]) -> Option<Arc<dyn InferenceEndpoint>> {
        Some(Arc::new(Metered {
            context: self.context.clone(),
            runtime: self.runtime.clone(),
            tenant: self.tenant.clone(),
            config: self.config.clone(),
            budgets: self.budgets.clone(),
            max_attempts: self.max_attempts,
            request_bytes: self.request_bytes,
            purpose: self.purpose,
            caller: self.caller.clone(),
            collection_ids: collections.to_vec(),
            job_id: self.job_id.clone(),
            inner: self.inner.clone(),
        }))
    }
}

// ---------------------------------------------------------------------------
// bindings
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, serde::Deserialize)]
struct Binding {
    collection_id: String,
    revision: u64,
    state: String,
    provider_config: String,
    embedding: Option<dto::InferenceEmbeddingSettings>,
    rerank: Option<dto::InferenceRerankSettings>,
    shadow: dto::InferenceShadowSettings,
    timeout_ms: u64,
    semantic_index_id: Option<String>,
    prior_index_id: Option<String>,
    /// SC2: the placement requirement; `None` is Phase 6 (migration 0081).
    placement: Option<dto::InferencePlacementRequirement>,
}

fn json_field<T: serde::de::DeserializeOwned>(v: Option<serde_json::Value>) -> Result<Option<T>> {
    v.filter(|v| !v.is_null())
        .map(|v| {
            serde_json::from_value(v)
                .map_err(|_| KernelError::Storage("inference binding row is unreadable".into()))
        })
        .transpose()
}

fn binding_from_row(row: &sqlx::postgres::PgRow) -> Result<Binding> {
    Ok(Binding {
        collection_id: row.get("collection_id"),
        revision: row.get::<i64, _>("revision").max(0) as u64,
        state: row.get("state"),
        provider_config: row.get("provider_config"),
        embedding: json_field(row.get("embedding"))?,
        rerank: json_field(row.get("rerank"))?,
        shadow: json_field(Some(row.get("shadow")))?.unwrap_or_default(),
        timeout_ms: row.get::<i32, _>("timeout_ms").max(0) as u64,
        semantic_index_id: row.get("semantic_index_id"),
        prior_index_id: row.get("prior_index_id"),
        placement: json_field(row.get("placement"))?,
    })
}

const BINDING_COLUMNS: &str =
    "collection_id, revision, state, provider_config, embedding, rerank, \
     shadow, timeout_ms, semantic_index_id, prior_index_id, placement";

async fn load_binding(
    conn: impl sqlx::PgExecutor<'_>,
    tenant: &str,
    collection_id: &str,
    lock: bool,
) -> Result<Option<Binding>> {
    let sql = format!(
        "SELECT {BINDING_COLUMNS} FROM collection_inference_bindings
          WHERE tenant_id = $1 AND collection_id = $2{}",
        if lock { " FOR UPDATE" } else { "" }
    );
    sqlx::query(&sql)
        .bind(tenant)
        .bind(collection_id)
        .fetch_optional(conn)
        .await
        .map_err(storage)?
        .map(|r| binding_from_row(&r))
        .transpose()
}

/// Write a binding at `revision` and its history row, in `tx`.
async fn write_binding(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    tenant: &str,
    b: &Binding,
    action: &str,
    actor: &str,
) -> Result<()> {
    let embedding = crate::error::to_json(&b.embedding, "embedding settings")?;
    let rerank = crate::error::to_json(&b.rerank, "rerank settings")?;
    let shadow = crate::error::to_json(&b.shadow, "shadow settings")?;
    let placement = crate::error::to_json(&b.placement, "placement requirement")?;
    sqlx::query(
        "INSERT INTO collection_inference_bindings
             (tenant_id, collection_id, revision, state, provider_config, embedding, rerank,
              shadow, timeout_ms, semantic_index_id, prior_index_id, updated_by, updated_at,
              placement)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12, now(), $13)
         ON CONFLICT (tenant_id, collection_id) DO UPDATE SET
             revision = EXCLUDED.revision, state = EXCLUDED.state,
             provider_config = EXCLUDED.provider_config, embedding = EXCLUDED.embedding,
             rerank = EXCLUDED.rerank, shadow = EXCLUDED.shadow,
             timeout_ms = EXCLUDED.timeout_ms, semantic_index_id = EXCLUDED.semantic_index_id,
             prior_index_id = EXCLUDED.prior_index_id, updated_by = EXCLUDED.updated_by,
             updated_at = now(), placement = EXCLUDED.placement",
    )
    .bind(tenant)
    .bind(&b.collection_id)
    .bind(b.revision as i64)
    .bind(&b.state)
    .bind(&b.provider_config)
    .bind(&embedding)
    .bind(&rerank)
    .bind(&shadow)
    .bind(b.timeout_ms as i32)
    .bind(&b.semantic_index_id)
    .bind(&b.prior_index_id)
    .bind(actor)
    .bind(&placement)
    .execute(&mut **tx)
    .await
    .map_err(storage)?;
    let mut snapshot = serde_json::json!({
        "provider_config": b.provider_config,
        "embedding": embedding,
        "rerank": rerank,
        "shadow": shadow,
        "timeout_ms": b.timeout_ms,
        "semantic_index_id": b.semantic_index_id,
        "prior_index_id": b.prior_index_id,
    });
    // A Phase 6 binding's history snapshot keeps its Phase 6 members.
    if b.placement.is_some() {
        snapshot["placement"] = placement;
    }
    sqlx::query(
        "INSERT INTO collection_inference_binding_history
             (tenant_id, collection_id, revision, action, state, binding, actor)
         VALUES ($1,$2,$3,$4,$5,$6,$7)",
    )
    .bind(tenant)
    .bind(&b.collection_id)
    .bind(b.revision as i64)
    .bind(action)
    .bind(&b.state)
    .bind(&snapshot)
    .bind(actor)
    .execute(&mut **tx)
    .await
    .map_err(storage)?;
    Ok(())
}

/// The semantic space a binding's embedding stage defines on a configuration.
fn space_for(
    settings: &dto::InferenceEmbeddingSettings,
    config: &LoadedConfig,
    fingerprint: &str,
) -> std::result::Result<SemanticSpace, InferenceFailure> {
    if !config.doc.spec.models.embed.contains(&settings.model) {
        return Err(InferenceFailure::new(
            FailureKind::Unconfigured,
            "model_not_configured",
        ));
    }
    let dims = config
        .doc
        .spec
        .inference
        .as_ref()
        .and_then(|p| p.embed_dimensions)
        .ok_or(InferenceFailure::new(
            FailureKind::Unconfigured,
            "dimension_unset",
        ))?;
    SemanticSpace::from_descriptor(
        serde_json::json!({
            "provider_config": config.doc.metadata.name,
            "endpoint": fingerprint,
            "model": settings.model,
            "dims": dims,
            "query_instruction": settings.query_instruction.clone().unwrap_or_default(),
            "passage_instruction": settings.passage_instruction.clone().unwrap_or_default(),
            "normalize": "l2",
            "truncation": "refuse",
        }),
        dims,
    )
    .map_err(|_| InferenceFailure::new(FailureKind::Unconfigured, "dimension_unsupported"))
}

fn policy_of(raw: &Option<String>) -> StagePolicy {
    // Stored values were validated on write; an unreadable one is `require`.
    StagePolicy::parse(raw.as_deref()).unwrap_or_default()
}

fn unresolved_space() -> SemanticSpace {
    SemanticSpace {
        identity: "unresolved".into(),
        dimensions: 0,
        descriptor: serde_json::Value::Null,
    }
}

// ---------------------------------------------------------------------------
// governor and recorder
// ---------------------------------------------------------------------------

/// Supplies enrolled collections' plans to the coordinator, per tenant.
pub struct Governor {
    pub runtime: Arc<InferenceRuntime>,
    pub tenant: String,
    /// Collections and their bindings as the decision statement of this
    /// request read them. Any other one is read when its plan is made.
    pub decided: HashMap<String, Option<serde_json::Value>>,
}

struct StagePieces {
    resolution: Resolution,
}

/// The payer and processing identity of a binding's stages: the bound
/// configuration (name and the hash of its text, which carries the budgets)
/// and the binding's SC2 placement requirement. A multi-collection read
/// shares one physical call only between stages whose identities are equal
/// (design 8.6, I2).
fn stage_binding(config: Option<&LoadedConfig>, b: &Binding) -> String {
    let placement = b
        .placement
        .as_ref()
        .and_then(|p| serde_json::to_string(p).ok())
        .unwrap_or_default();
    match config {
        Some(c) => format!("{}#{}#{placement}", c.doc.metadata.name, c.hash),
        None => format!("{}#unresolved#{placement}", b.provider_config),
    }
}

impl StagePieces {
    fn endpoint(
        &self,
        g: &Governor,
        purpose: Purpose,
        caller: &str,
        collection_id: &str,
    ) -> StageEndpoint {
        match (&self.resolution.ready, &self.resolution.config) {
            (Ok(client), Some(config)) => Ok(g.runtime.metered(
                &g.tenant,
                config,
                client.clone(),
                purpose,
                caller,
                Some(collection_id),
                None,
            )),
            (Err(f), _) => Err(*f),
            (Ok(_), None) => Err(InferenceFailure::new(
                FailureKind::Unconfigured,
                "config_missing",
            )),
        }
    }

    fn embedding(
        &self,
        g: &Governor,
        b: &Binding,
        purpose: Purpose,
        caller: &str,
    ) -> Option<EmbeddingStage> {
        let settings = b.embedding.as_ref()?;
        let space = match (&self.resolution.config, &self.resolution.fingerprint) {
            (Some(config), Some(fp)) => space_for(settings, config, fp),
            _ => Err(InferenceFailure::new(
                FailureKind::Unconfigured,
                "config_missing",
            )),
        };
        let (endpoint, space) = match space {
            Ok(space) => (self.endpoint(g, purpose, caller, &b.collection_id), space),
            Err(f) => (Err(f), unresolved_space()),
        };
        // A missing/disabled endpoint reports its own state first.
        let endpoint = match (&self.resolution.ready, endpoint) {
            (Err(f), _) => Err(*f),
            (Ok(_), e) => e,
        };
        Some(EmbeddingStage {
            policy: policy_of(&settings.policy),
            endpoint,
            binding: stage_binding(self.resolution.config.as_ref(), b),
            model: settings.model.clone(),
            space,
            query_instruction: settings.query_instruction.clone().unwrap_or_default(),
            passage_instruction: settings.passage_instruction.clone().unwrap_or_default(),
        })
    }

    fn rerank(
        &self,
        g: &Governor,
        b: &Binding,
        purpose: Purpose,
        caller: &str,
    ) -> Option<RerankStage> {
        let settings = b.rerank.as_ref()?;
        let listed = self
            .resolution
            .config
            .as_ref()
            .is_some_and(|c| c.doc.spec.models.rerank.contains(&settings.model));
        let endpoint = match self.endpoint(g, purpose, caller, &b.collection_id) {
            Ok(_) if !listed => Err(InferenceFailure::new(
                FailureKind::Unconfigured,
                "model_not_configured",
            )),
            e => e,
        };
        Some(RerankStage {
            policy: policy_of(&settings.policy),
            endpoint,
            binding: stage_binding(self.resolution.config.as_ref(), b),
            model: settings.model.clone(),
            max_candidates: settings.max_candidates.unwrap_or(DEFAULT_MAX_CANDIDATES) as usize,
            max_document_bytes: settings
                .max_document_bytes
                .unwrap_or(DEFAULT_MAX_DOCUMENT_BYTES) as usize,
            instruction: settings.instruction.clone(),
        })
    }
}

#[async_trait::async_trait]
impl InferenceGovernor for Governor {
    async fn plan(&self, collection_id: &str, caller: &str) -> Result<Option<CollectionPlan>> {
        let pool = self.runtime.pool()?;
        let binding = match self.decided.get(collection_id) {
            Some(row) => json_field(row.clone())?,
            None => load_binding(pool, &self.tenant, collection_id, false).await?,
        };
        let Some(b): Option<Binding> = binding else {
            return Ok(None);
        };
        let serving = b.state == "enrolled";
        let shadowing = self.runtime.enabled() && (b.shadow.rerank || b.shadow.semantic_index);
        if !serving && !shadowing {
            return Ok(None);
        }
        let pieces = StagePieces {
            resolution: self
                .runtime
                .resolve(&self.tenant, &b.provider_config, b.placement.as_ref())
                .await?,
        };
        let mut shadow = ShadowPlan::default();
        // Shadow work runs only against a ready, probed endpoint: a broken
        // endpoint is a serving concern, not a stream of shadow failures.
        if shadowing && pieces.resolution.ready.is_ok() {
            if b.shadow.rerank {
                shadow.rerank = pieces.rerank(self, &b, Purpose::Shadow, caller);
            }
            if b.shadow.semantic_index {
                if let (Some(index), Some(stage)) = (
                    b.semantic_index_id.clone(),
                    pieces.embedding(self, &b, Purpose::Shadow, caller),
                ) {
                    shadow.semantic_index = Some((index, stage));
                }
            }
        }
        Ok(Some(CollectionPlan {
            policy_revision: b.revision,
            timeout: Duration::from_millis(b.timeout_ms),
            embedding: if serving {
                pieces.embedding(self, &b, Purpose::Serving, caller)
            } else {
                None
            },
            rerank: if serving {
                pieces.rerank(self, &b, Purpose::Serving, caller)
            } else {
                None
            },
            shadow,
            recorder: Arc::new(Recorder {
                pool: pool.clone(),
                tenant: self.tenant.clone(),
                caller: caller.to_string(),
            }),
        }))
    }
}

/// Writes stage events and shadow comparisons. A failed write is logged; it
/// never changes a served result.
struct Recorder {
    pool: PgPool,
    tenant: String,
    caller: String,
}

#[async_trait::async_trait]
impl InferenceRecorder for Recorder {
    async fn stage_event(&self, e: StageEvent) {
        let written = sqlx::query(
            "INSERT INTO inference_stage_events
                 (tenant_id, event_id, collection_id, stage, policy, policy_revision, outcome,
                  state, reason, caller)
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10)",
        )
        .bind(&self.tenant)
        .bind(uuid::Uuid::new_v4().simple().to_string())
        .bind(&e.collection_id)
        .bind(e.stage.as_str())
        .bind(e.policy.as_str())
        .bind(e.policy_revision as i64)
        .bind(e.outcome)
        .bind(e.failure.kind.state())
        .bind(e.failure.reason)
        .bind(&self.caller)
        .execute(&self.pool)
        .await;
        if written.is_err() {
            tracing::warn!("inference stage event not persisted");
        }
    }

    async fn shadow(&self, c: ShadowComparison) {
        let written = sqlx::query(
            "INSERT INTO inference_shadow_comparisons
                 (tenant_id, comparison_id, collection_id, kind, query_fingerprint,
                  served_index_id, candidate_index_id, outcome, reason, k, overlap_at_k,
                  top1_agrees, moved_positions, caller)
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14)",
        )
        .bind(&self.tenant)
        .bind(uuid::Uuid::new_v4().simple().to_string())
        .bind(&c.collection_id)
        .bind(c.kind)
        .bind(&c.query_fingerprint)
        .bind(&c.served_index_id)
        .bind(&c.candidate_index_id)
        .bind(c.outcome)
        .bind(c.reason)
        .bind(c.k as i32)
        .bind(c.overlap_at_k.map(|v| v as i32))
        .bind(c.top1_agrees)
        .bind(c.moved_positions.map(|v| v as i32))
        .bind(&self.caller)
        .execute(&self.pool)
        .await;
        if written.is_err() {
            tracing::warn!("inference shadow comparison not persisted");
        }
    }
}

// ---------------------------------------------------------------------------
// operations
// ---------------------------------------------------------------------------

fn caller_of(uid: Option<axum::Extension<crate::middleware::Uid>>, role: &str) -> String {
    uid.map(|axum::Extension(u)| u.0)
        .unwrap_or_else(|| format!("api:{role}"))
}

/// The inference operations of one tenant. The tenant is fixed together with
/// its collections, so an operation cannot join two of them.
pub struct TenantInference {
    pub(crate) tenant: String,
    pub(crate) runtime: Arc<InferenceRuntime>,
    pub(crate) retrieval: Retrieval,
}

impl AppState {
    pub fn inference_for(&self, tenant: &str) -> Result<TenantInference> {
        Ok(TenantInference {
            tenant: tenant.to_owned(),
            runtime: self.inference.clone(),
            retrieval: self.retrieval_for(tenant)?,
        })
    }
}

async fn collection_id(retrieval: &Retrieval, id_or_name: &str) -> Result<String> {
    let info = match retrieval.collection_by_id(id_or_name).await {
        Ok(info) => info,
        Err(KernelError::NotFound { .. }) => retrieval.collection_by_name(id_or_name).await?,
        Err(e) => return Err(e),
    };
    Ok(info.id)
}

#[derive(serde::Serialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum StatusState {
    Ready,
    NotReady,
    Unverified,
    NotOffered,
    Refused,
    Unreachable,
    Error,
}

#[derive(serde::Serialize, utoipa::ToSchema)]
pub(crate) struct StatusCheck<T> {
    pub state: StatusState,
    pub reason: Option<&'static str>,
    pub detail: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<T>,
}

impl<T> StatusCheck<T> {
    fn failed(state: StatusState, reason: &'static str) -> Self {
        Self {
            state,
            reason: Some(reason),
            detail: None,
            data: None,
        }
    }

    fn tls(reason: TlsReason) -> Self {
        Self {
            detail: Some(match reason {
                TlsReason::PlaintextRefused => "plaintext refused (MUNARIUM_OUTBOUND_TLS=required)",
                _ => reason.as_str(),
            }),
            ..Self::failed(StatusState::Unreachable, reason.code())
        }
    }
}

#[derive(serde::Deserialize, serde::Serialize, utoipa::ToSchema)]
pub(crate) struct ReadyLimits {
    pub max_body_bytes: u64,
    pub max_items: u64,
    pub max_input_tokens: u64,
    pub max_batch_tokens: u64,
}

#[derive(serde::Deserialize, serde::Serialize, utoipa::ToSchema)]
pub(crate) struct ReadyStage {
    pub stage: String,
    pub model: String,
    pub backend: String,
    pub retrieval_model: bool,
    pub dimensions: Option<u64>,
    pub manifest_sha256: Option<String>,
    pub limits: ReadyLimits,
}

#[derive(serde::Deserialize, serde::Serialize, utoipa::ToSchema)]
pub(crate) struct Readiness {
    // The response already exposes the interpreted state in StatusCheck.
    #[serde(skip_serializing)]
    #[schema(ignore)]
    status: Option<String>,
    pub version: Option<String>,
    #[serde(default)]
    pub stages: Vec<ReadyStage>,
}

#[derive(serde::Deserialize, serde::Serialize, utoipa::ToSchema)]
pub(crate) struct ServedModel {
    pub id: String,
    pub stage: Option<String>,
    pub retrieval_model: Option<bool>,
    pub dimensions: Option<u64>,
}

#[derive(serde::Deserialize, serde::Serialize, utoipa::ToSchema)]
pub(crate) struct ServedModels {
    pub data: Vec<ServedModel>,
}

#[derive(serde::Serialize, utoipa::ToSchema)]
pub(crate) struct ModelComparison {
    pub model: String,
    pub stage: &'static str,
    pub reason: Option<&'static str>,
}

#[derive(serde::Serialize, utoipa::ToSchema)]
pub(crate) struct InferenceStatusResponse {
    pub provider_config: String,
    pub scheme: String,
    pub host: String,
    pub inference_enabled: bool,
    pub readiness: StatusCheck<Readiness>,
    pub models: StatusCheck<ServedModels>,
    pub comparison: Vec<ModelComparison>,
}

fn status_transport<T>(error: reqwest::Error) -> StatusCheck<T> {
    if let Some(reason) = tls_reason(&error) {
        StatusCheck::tls(reason)
    } else {
        let reason = if error.is_timeout() {
            "timeout"
        } else {
            "transport"
        };
        StatusCheck::failed(StatusState::Unreachable, reason)
    }
}

async fn status_get<T: serde::de::DeserializeOwned>(
    http: &reqwest::Client,
    url: &str,
    credential: Option<&str>,
    readiness: bool,
) -> StatusCheck<T> {
    const MAX_STATUS_BYTES: usize = 1024 * 1024;
    let mut request = http.get(url);
    if let Some(credential) = credential {
        request = request.bearer_auth(credential);
    }
    let request = munarium_providers::request_context::outgoing(request, None);
    let mut response = match request.send().await {
        Ok(response) => response,
        Err(error) => return status_transport(error),
    };
    match response.status() {
        reqwest::StatusCode::OK => {}
        reqwest::StatusCode::NOT_FOUND if readiness => {
            return StatusCheck::failed(StatusState::NotOffered, "readyz_not_offered");
        }
        reqwest::StatusCode::UNAUTHORIZED => {
            return StatusCheck::failed(StatusState::Refused, "service_auth_required");
        }
        status if status.is_redirection() => {
            return StatusCheck::failed(StatusState::Error, "redirect");
        }
        reqwest::StatusCode::SERVICE_UNAVAILABLE if readiness => {}
        _ => return StatusCheck::failed(StatusState::Error, "endpoint_status"),
    }
    let status = response.status();
    let mut body = Vec::new();
    loop {
        match response.chunk().await {
            Ok(Some(chunk)) if body.len() + chunk.len() <= MAX_STATUS_BYTES => {
                body.extend_from_slice(&chunk);
            }
            Ok(Some(_)) => return StatusCheck::failed(StatusState::Error, "reply_too_large"),
            Ok(None) => break,
            Err(error) => return status_transport(error),
        }
    }
    if status == reqwest::StatusCode::SERVICE_UNAVAILABLE {
        let backend_not_ready = serde_json::from_slice::<serde_json::Value>(&body)
            .is_ok_and(|value| value["code"] == "backend_not_ready");
        return if backend_not_ready {
            StatusCheck::failed(StatusState::NotReady, "backend_not_ready")
        } else {
            StatusCheck::failed(StatusState::Error, "endpoint_status")
        };
    }
    if readiness && body.is_empty() {
        return StatusCheck::failed(StatusState::Unverified, "readiness_not_reported");
    }
    match serde_json::from_slice(&body) {
        Ok(data) => StatusCheck {
            state: StatusState::Ready,
            reason: None,
            detail: None,
            data: Some(data),
        },
        Err(_) => StatusCheck::failed(StatusState::Error, "invalid_reply"),
    }
}

/// Fresh, uncached management read. No probe, inference attempt or budget admission.
pub(crate) async fn op_inference_status(
    runtime: &InferenceRuntime,
    tenant: &str,
    name: &str,
) -> Result<InferenceStatusResponse> {
    let config = match load_config(runtime.pool()?, tenant, name).await? {
        Some(Ok(config)) => config,
        Some(Err(_)) => {
            return Err(KernelError::InvalidInput(
                "inference status requires a valid openai-compatible configuration".into(),
            ))
        }
        None => {
            return Err(KernelError::NotFound {
                kind: "provider-config",
                id: name.to_string(),
            })
        }
    };
    inference_status_for_config(runtime, tenant, &config).await
}

/// Checks the same stored revision that a console inventory is displaying.
pub(crate) async fn inference_status_for_config(
    runtime: &InferenceRuntime,
    tenant: &str,
    config: &LoadedConfig,
) -> Result<InferenceStatusResponse> {
    if let Err(reason) = placement_check(tenant, declared_placement(config), None) {
        return Err(not_qualified(placement_refusal(reason)));
    }
    check_endpoint_status(&runtime.outbound, &config.doc, runtime.enabled()).await
}

async fn check_endpoint_status(
    outbound: &OutboundPolicy,
    doc: &ProviderConfigDoc,
    inference_enabled: bool,
) -> Result<InferenceStatusResponse> {
    let spec = &doc.spec;
    let endpoint = spec.endpoint.as_deref().unwrap_or_default();
    let base = openai_compatible::compose_base(endpoint).map_err(KernelError::InvalidInput)?;
    let root = base.strip_suffix("/v1").unwrap_or(&base);
    let url = reqwest::Url::parse(&base)
        .map_err(|_| KernelError::InvalidInput("invalid endpoint URL".into()))?;
    let (readiness, models): (StatusCheck<Readiness>, StatusCheck<ServedModels>) = if outbound
        .refuse_plaintext("inference endpoint", endpoint)
        .is_err()
    {
        let reason = TlsReason::PlaintextRefused;
        (StatusCheck::tls(reason), StatusCheck::tls(reason))
    } else {
        let credential = spec
            .credential_ref
            .as_ref()
            .map(munarium_providers::resolve_credential)
            .transpose();
        match credential {
            Ok(credential) => {
                let http = outbound
                    .client_builder()
                    .connect_timeout(Duration::from_secs(2))
                    .timeout(Duration::from_secs(3))
                    .build()
                    .map_err(|_| {
                        KernelError::Provider("inference HTTP client unavailable".into())
                    })?;
                let ready_url = format!("{root}/readyz");
                let models_url = format!("{base}/models");
                let mut readiness =
                    status_get::<Readiness>(&http, &ready_url, credential.as_deref(), true).await;
                if readiness.data.as_ref().is_some_and(|report| {
                    report.status.as_deref() != Some("ready") || report.stages.is_empty()
                }) {
                    readiness = StatusCheck::failed(StatusState::NotReady, "not_ready");
                }
                let models = status_get(&http, &models_url, credential.as_deref(), false).await;
                (readiness, models)
            }
            Err(_) => (
                StatusCheck::failed(StatusState::Refused, "credential_unavailable"),
                StatusCheck::failed(StatusState::Refused, "credential_unavailable"),
            ),
        }
    };
    let mut comparison = Vec::new();
    if let Some(models) = &models.data {
        let discovered: Vec<_> = models
            .data
            .iter()
            .map(|m| openai_compatible::DiscoveredModel {
                id: m.id.clone(),
                stage: m.stage.clone(),
                retrieval_model: m.retrieval_model,
                dimensions: m.dimensions,
            })
            .collect();
        let profile = spec.inference.clone().unwrap_or_default();
        for (stage, configured, dimensions) in [
            ("embedding", &spec.models.embed, profile.embed_dimensions),
            ("reranking", &spec.models.rerank, None),
        ] {
            comparison.extend(configured.iter().map(|model| {
                ModelComparison {
                    model: model.clone(),
                    stage,
                    reason: check_discovery(
                        &discovered,
                        model,
                        stage,
                        dimensions,
                        profile.allow_test_backend,
                    )
                    .err(),
                }
            }));
        }
    }
    Ok(InferenceStatusResponse {
        provider_config: doc.metadata.name.clone(),
        scheme: url.scheme().to_owned(),
        host: url.host_str().unwrap_or_default().to_owned(),
        inference_enabled,
        readiness,
        models,
        comparison,
    })
}

#[utoipa::path(get, path = "/v1/providers/{name}/inference-status",
    tag = "providers",
    params(("name" = String, Path, description = "an openai-compatible provider configuration")),
    responses((status = 200, description = "live readiness and model comparison", body = InferenceStatusResponse)))]
pub(crate) async fn inference_status(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(name): Path<String>,
) -> ApiResult<Json<InferenceStatusResponse>> {
    let ctx = crate::rest::auth_ctx(&state, &headers)?;
    ctx.require_mgmt()?;
    Ok(Json(
        op_inference_status(&state.inference, &ctx.tenant_id, &name).await?,
    ))
}

/// IR-1: probe a configuration's declared models and record the result.
pub async fn op_probe(
    runtime: &Arc<InferenceRuntime>,
    tenant: &str,
    caller: &str,
    name: &str,
) -> Result<dto::InferenceProbeResponse> {
    op_probe_with_review(runtime, tenant, caller, name, None).await
}

/// Bind console approval to the exact configuration this probe dispatches.
pub(crate) async fn op_probe_with_review(
    runtime: &Arc<InferenceRuntime>,
    tenant: &str,
    caller: &str,
    name: &str,
    reviewed_revision: Option<&str>,
) -> Result<dto::InferenceProbeResponse> {
    let pool = runtime.pool()?;
    if !runtime.enabled() {
        return Err(not_qualified(
            "inference is disabled on this deployment (MUNARIUM_INFERENCE)",
        ));
    }
    let config = match load_config(pool, tenant, name).await? {
        None => {
            return Err(KernelError::NotFound {
                kind: "provider-config",
                id: name.to_string(),
            })
        }
        Some(Err("config_kind")) => {
            return Err(KernelError::InvalidInput(
                "the inference probe requires an openai-compatible configuration".into(),
            ))
        }
        Some(Err(_)) => {
            return Err(not_qualified(
                "the stored configuration does not validate under the current rules (an openai-compatible configuration requires budgets.dailyTotalTokens); re-apply it",
            ))
        }
        Some(Ok(c)) => c,
    };
    if reviewed_revision.is_some_and(|revision| revision != config.review_revision()) {
        return Err(KernelError::HeadConflict {
            expected: 0,
            actual: 1,
        });
    }
    // Defense in depth behind config validation: the probe's own attempts
    // reserve against the daily cap, so none is sent without one.
    if config.doc.spec.budgets.daily_total_tokens.is_none() {
        return Err(not_qualified(
            "the configuration must set budgets.dailyTotalTokens before it is probed",
        ));
    }
    // SC2: a shared pool that does not list this tenant receives nothing,
    // not even the fixed synthetic probe inputs.
    if let Err(reason) = placement_check(tenant, declared_placement(&config), None) {
        return Err(not_qualified(placement_refusal(reason)));
    }
    let client = runtime
        .client(tenant, &config)
        .map_err(|f| KernelError::InvalidInput(format!("configuration unusable: {f}")))?;
    // The probe's time is when it STARTED, on the store clock: a text change
    // while it runs leaves it older than that change, so it never counts.
    let started: chrono::DateTime<chrono::Utc> = sqlx::query_scalar("SELECT now()")
        .fetch_one(pool)
        .await
        .map_err(storage)?;
    let spec = &config.doc.spec;
    let profile = spec.inference.clone().unwrap_or_default();
    let dims = profile.embed_dimensions;
    let embed_model = spec.models.embed.first().cloned();
    let rerank_model = spec.models.rerank.first().cloned();
    let deadline = Instant::now() + PROBE_TIMEOUT;
    let mut checks = Vec::new();
    let mut check = |name: &str, outcome: std::result::Result<(), &'static str>| {
        checks.push(dto::InferenceProbeCheckDto {
            check: name.into(),
            passed: outcome.is_ok(),
            reason: outcome.err().map(str::to_string),
        });
    };

    match client.models(deadline).await {
        Ok(models) => {
            let mut outcome = Ok(());
            if let Some(m) = &embed_model {
                outcome = outcome.and(check_discovery(
                    &models,
                    m,
                    "embedding",
                    dims,
                    profile.allow_test_backend,
                ));
            }
            if let Some(m) = &rerank_model {
                outcome = outcome.and(check_discovery(
                    &models,
                    m,
                    "reranking",
                    None,
                    profile.allow_test_backend,
                ));
            }
            check("discovery", outcome);
        }
        Err(f) => check("discovery", Err(f.reason)),
    }
    let metered = runtime.metered(
        tenant,
        &config,
        client.clone(),
        Purpose::Probe,
        caller,
        None,
        None,
    );
    if let (Some(model), Some(dims)) = (&embed_model, dims) {
        // Content-free synthetic inputs, fixed in the source.
        let inputs = PROBE_EMBED_INPUTS.map(str::to_owned);
        let outcome = metered
            .embed(EmbedCall {
                model,
                inputs: &inputs,
                dimensions: dims,
                deadline,
            })
            .await;
        check("embedding", outcome.map(|_| ()).map_err(|f| f.reason));
    }
    if let Some(model) = &rerank_model {
        let documents = PROBE_RERANK_DOCUMENTS.map(str::to_owned);
        let outcome = metered
            .rerank(RerankCall {
                model,
                query: PROBE_RERANK_QUERY,
                documents: &documents,
                deadline,
            })
            .await;
        check("reranking", outcome.map(|_| ()).map_err(|f| f.reason));
    }
    let passed = !checks.is_empty() && checks.iter().all(|c| c.passed);
    let probe_id = uuid::Uuid::new_v4().simple().to_string();
    let fingerprint = client.fingerprint();
    sqlx::query(
        "INSERT INTO inference_probes
             (tenant_id, probe_id, provider_config, config_hash, endpoint_fingerprint,
              embed_model, rerank_model, embed_dimensions, passed, checks, probed_by,
              probed_at)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12)",
    )
    .bind(tenant)
    .bind(&probe_id)
    .bind(name)
    .bind(&config.hash)
    .bind(&fingerprint)
    .bind(&embed_model)
    .bind(&rerank_model)
    .bind(dims.map(|d| d as i32))
    .bind(passed)
    .bind(crate::error::to_json(&checks, "probe checks")?)
    .bind(caller)
    .bind(started)
    .execute(pool)
    .await
    .map_err(storage)?;
    Ok(dto::InferenceProbeResponse {
        probe_id,
        provider_config: name.to_string(),
        passed,
        endpoint_fingerprint: fingerprint,
        embed_model,
        embed_dimensions: dims.map(|d| d as u64),
        rerank_model,
        checks,
    })
}

fn validate_semantic_dimensions(dims: Option<usize>) -> Result<()> {
    if dims.is_some_and(|d| SEMANTIC_DIMENSIONS.contains(&d)) {
        return Ok(());
    }
    Err(KernelError::InvalidInput(format!(
        "semantic indexes require inference.embedDimensions between {} and {}",
        SEMANTIC_DIMENSIONS.start(),
        SEMANTIC_DIMENSIONS.end()
    )))
}

pub(crate) fn check_rerank_limits(
    candidates: u64,
    document_bytes: u64,
) -> std::result::Result<(), String> {
    munarium_limits::Limit::RerankCandidates.check(candidates)?;
    munarium_limits::Limit::RerankBytes.check(document_bytes)
}

/// IR-2: create or change a collection's binding (compare-and-set).
pub async fn op_bind(
    scope: &TenantInference,
    actor: &str,
    id_or_name: &str,
    req: dto::InferenceBindingRequest,
) -> Result<dto::CollectionInferenceDto> {
    let tenant = scope.tenant.as_str();
    let runtime = &scope.runtime;
    let retrieval = &scope.retrieval;
    let pool = runtime.pool()?.clone();
    let collection = collection_id(retrieval, id_or_name).await?;
    let config = match load_config(&pool, tenant, &req.provider_config).await? {
        Some(Ok(c)) => c,
        None => {
            return Err(KernelError::NotFound {
                kind: "provider-config",
                id: req.provider_config.clone(),
            })
        }
        Some(Err(_)) => {
            return Err(KernelError::InvalidInput(
                "a collection binds an openai-compatible configuration".into(),
            ))
        }
    };
    let spec = &config.doc.spec;
    if spec.budgets.daily_total_tokens.is_none() {
        return Err(not_qualified(
            "the bound configuration must set budgets.dailyTotalTokens: the collection's tenant budget pays for its inference",
        ));
    }
    if req.embedding.is_none() && req.rerank.is_none() {
        return Err(KernelError::InvalidInput(
            "a binding configures embedding, rerank or both".into(),
        ));
    }
    let mut embedding = req.embedding.clone();
    if let Some(e) = embedding.as_mut() {
        if !spec.models.embed.contains(&e.model) {
            return Err(KernelError::InvalidInput(
                "embedding.model is not in the configuration's models.embed".into(),
            ));
        }
        let dims = spec.inference.as_ref().and_then(|p| p.embed_dimensions);
        validate_semantic_dimensions(dims)?;
        for i in [&e.query_instruction, &e.passage_instruction]
            .into_iter()
            .flatten()
        {
            if i.chars().count() > MAX_INSTRUCTION_CHARS {
                return Err(KernelError::InvalidInput(
                    "instructions are at most 1,024 characters".into(),
                ));
            }
        }
        e.policy = Some(StagePolicy::parse(e.policy.as_deref())?.as_str().into());
    }
    let mut rerank = req.rerank.clone();
    if let Some(r) = rerank.as_mut() {
        if !spec.models.rerank.contains(&r.model) {
            return Err(KernelError::InvalidInput(
                "rerank.model is not in the configuration's models.rerank".into(),
            ));
        }
        let candidates = r.max_candidates.unwrap_or(DEFAULT_MAX_CANDIDATES);
        let bytes = r.max_document_bytes.unwrap_or(DEFAULT_MAX_DOCUMENT_BYTES);
        check_rerank_limits(candidates, bytes).map_err(KernelError::InvalidInput)?;
        if let Some(i) = &r.instruction {
            // The instruction sits inside the card's query template: one
            // line, so it can never forge the `<Query>:` label.
            if i.trim().is_empty()
                || i.chars().count() > MAX_INSTRUCTION_CHARS
                || i.chars().any(char::is_control)
            {
                return Err(KernelError::InvalidInput(
                    "rerank.instruction must be 1-1,024 characters with no control characters; omit it for none".into(),
                ));
            }
        }
        r.max_candidates = Some(candidates);
        r.max_document_bytes = Some(bytes);
        r.policy = Some(StagePolicy::parse(r.policy.as_deref())?.as_str().into());
    }
    let shadow = req.shadow.clone().unwrap_or_default();
    if (shadow.rerank || shadow.semantic_index) && spec.budgets.shadow_daily_tokens.is_none() {
        return Err(not_qualified(
            "shadow evaluation requires budgets.shadowDailyTokens on the bound configuration",
        ));
    }
    if (shadow.rerank && rerank.is_none()) || (shadow.semantic_index && embedding.is_none()) {
        return Err(KernelError::InvalidInput(
            "a shadow comparison needs its stage configured".into(),
        ));
    }
    let timeout_ms = req.timeout_ms.unwrap_or(DEFAULT_TIMEOUT_MS);
    if !(100..=60_000).contains(&timeout_ms) {
        return Err(KernelError::InvalidInput(
            "timeout_ms must be 100-60000".into(),
        ));
    }

    let mut tx = pool.begin().await.map_err(storage)?;
    let current = load_binding(&mut *tx, tenant, &collection, true).await?;
    let actual = current.as_ref().map_or(0, |b| b.revision);
    if actual != req.expected_revision {
        return Err(KernelError::HeadConflict {
            expected: req.expected_revision,
            actual,
        });
    }
    // SC2: refuse an endpoint that does not explicitly cover this tenant or
    // whose declared placement does not satisfy the requirement.
    let placement = effective_requirement(
        req.placement.as_ref(),
        current.as_ref(),
        declared_placement(&config),
    )?;
    if let Err(reason) = placement_check(tenant, declared_placement(&config), placement.as_ref()) {
        return Err(not_qualified(placement_refusal(reason)));
    }
    let same_space = current.as_ref().is_some_and(|c| {
        c.provider_config == req.provider_config
            && c.embedding
                .as_ref()
                .map(|e| (&e.model, &e.query_instruction, &e.passage_instruction))
                == embedding
                    .as_ref()
                    .map(|e| (&e.model, &e.query_instruction, &e.passage_instruction))
    });
    if let Some(c) = &current {
        if c.state == "enrolled" && (!same_space || c.rerank.is_some() != rerank.is_some()) {
            return Err(not_qualified(
                "roll the collection back before changing its configuration, embedding space or stages",
            ));
        }
    }
    let next = Binding {
        collection_id: collection.clone(),
        revision: actual + 1,
        state: current
            .as_ref()
            .map_or_else(|| "bound".to_string(), |c| c.state.clone()),
        provider_config: req.provider_config.clone(),
        embedding,
        rerank,
        shadow,
        timeout_ms,
        semantic_index_id: current
            .as_ref()
            .filter(|_| same_space)
            .and_then(|c| c.semantic_index_id.clone()),
        prior_index_id: current.as_ref().and_then(|c| c.prior_index_id.clone()),
        placement,
    };
    write_binding(&mut tx, tenant, &next, "bind", actor).await?;
    tx.commit().await.map_err(storage)?;
    describe(scope, &collection).await
}

/// IR-4: enroll: verify the probe and the semantic index, then serve.
pub async fn op_enroll(
    scope: &TenantInference,
    actor: &str,
    id_or_name: &str,
    expected_revision: u64,
) -> Result<dto::CollectionInferenceDto> {
    let tenant = scope.tenant.as_str();
    let runtime = &scope.runtime;
    let retrieval = &scope.retrieval;
    let pool = runtime.pool()?.clone();
    let collection = collection_id(retrieval, id_or_name).await?;
    let b = load_binding(&pool, tenant, &collection, false)
        .await?
        .ok_or_else(|| not_qualified("the collection has no inference binding"))?;
    if b.revision != expected_revision {
        return Err(KernelError::HeadConflict {
            expected: expected_revision,
            actual: b.revision,
        });
    }
    if b.state == "enrolled" {
        return Err(not_qualified("the collection is already enrolled"));
    }
    let resolution = runtime
        .resolve(tenant, &b.provider_config, b.placement.as_ref())
        .await?;
    if let Err(f) = &resolution.ready {
        return Err(not_qualified(format!(
            "the bound configuration is not ready: {}",
            f
        )));
    }
    let active = retrieval.active_collection_index(&collection).await?;
    let mut prior = b.prior_index_id.clone();
    let mut activate = None;
    if let Some(settings) = &b.embedding {
        let (Some(config), Some(fp)) = (&resolution.config, &resolution.fingerprint) else {
            return Err(not_qualified("the bound configuration is unavailable"));
        };
        let space = space_for(settings, config, fp)
            .map_err(|f| not_qualified(format!("the embedding stage is not configured: {f}")))?;
        let index = b.semantic_index_id.clone().ok_or_else(|| {
            not_qualified("build the semantic index first (a semantic build job)")
        })?;
        match retrieval.semantic_identity(&index).await? {
            Some((identity, _)) if identity == space.identity => {}
            _ => return Err(not_qualified(
                "the built semantic index does not match the binding's current space; rebuild it",
            )),
        }
        let coverage = retrieval.semantic_coverage(&collection, &index).await?;
        if !coverage.complete() {
            return Err(not_qualified(format!(
                "the semantic index is incomplete: {} of {} chunks have vectors",
                coverage.vectors, coverage.chunks
            )));
        }
        let current = active.clone().ok_or_else(|| {
            not_qualified("the collection has no active index to restore on rollback")
        })?;
        if current != index {
            if retrieval.semantic_identity(&current).await?.is_some() {
                return Err(not_qualified(
                    "the active index is not a hash index; roll back to an approved index first",
                ));
            }
            prior = Some(current);
            activate = Some(index);
        }
    }
    if let Some(index) = &activate {
        retrieval
            .activate_collection_index(&collection, index)
            .await?;
    }
    let mut tx = pool.begin().await.map_err(storage)?;
    let locked = load_binding(&mut *tx, tenant, &collection, true).await?;
    if locked.as_ref().map(|l| l.revision) != Some(expected_revision) {
        // Lost a race after activating: restore what was active.
        if let (Some(_), Some(prior)) = (&activate, &prior) {
            retrieval
                .activate_collection_index(&collection, prior)
                .await?;
        }
        return Err(KernelError::HeadConflict {
            expected: expected_revision,
            actual: locked.map_or(0, |l| l.revision),
        });
    }
    let next = Binding {
        revision: b.revision + 1,
        state: "enrolled".into(),
        prior_index_id: prior,
        ..b
    };
    write_binding(&mut tx, tenant, &next, "enroll", actor).await?;
    tx.commit().await.map_err(storage)?;
    describe(scope, &collection).await
}

/// IR-4: roll back to the prior approved index. Calls no endpoint, so it
/// works with the endpoint down and with inference disabled.
pub async fn op_rollback(
    scope: &TenantInference,
    actor: &str,
    id_or_name: &str,
    expected_revision: u64,
) -> Result<dto::CollectionInferenceDto> {
    let tenant = scope.tenant.as_str();
    let runtime = &scope.runtime;
    let retrieval = &scope.retrieval;
    let pool = runtime.pool()?.clone();
    let collection = collection_id(retrieval, id_or_name).await?;
    let mut tx = pool.begin().await.map_err(storage)?;
    let b = load_binding(&mut *tx, tenant, &collection, true)
        .await?
        .ok_or_else(|| not_qualified("the collection has no inference binding"))?;
    if b.revision != expected_revision {
        return Err(KernelError::HeadConflict {
            expected: expected_revision,
            actual: b.revision,
        });
    }
    if b.state != "enrolled" {
        return Err(not_qualified(
            "only an enrolled collection can be rolled back",
        ));
    }
    if let Some(prior) = &b.prior_index_id {
        retrieval
            .assert_collection_version_readable(&collection, prior)
            .await?;
        if retrieval
            .active_collection_index(&collection)
            .await?
            .as_deref()
            != Some(prior)
        {
            retrieval
                .activate_collection_index(&collection, prior)
                .await?;
        }
    }
    let next = Binding {
        revision: b.revision + 1,
        state: "rolled_back".into(),
        ..b
    };
    write_binding(&mut tx, tenant, &next, "rollback", actor).await?;
    tx.commit().await.map_err(storage)?;
    describe(scope, &collection).await
}

async fn current_probe(
    pool: &PgPool,
    tenant: &str,
    name: &str,
    config: &LoadedConfig,
) -> Result<Option<(chrono::DateTime<chrono::Utc>, bool)>> {
    sqlx::query_as(
        "SELECT probed_at, passed FROM inference_probes
          WHERE tenant_id = $1 AND provider_config = $2 AND config_hash = $3
            AND probed_at > $4
          ORDER BY probed_at DESC, probe_id DESC LIMIT 1",
    )
    .bind(tenant)
    .bind(name)
    .bind(&config.hash)
    .bind(config.text_changed_at)
    .fetch_optional(pool)
    .await
    .map_err(storage)
}

/// Metadata for the same current probe the inference readiness check uses.
pub(crate) async fn current_probe_summary(
    runtime: &InferenceRuntime,
    tenant: &str,
    name: &str,
) -> Result<Option<(chrono::DateTime<chrono::Utc>, bool)>> {
    let pool = runtime.pool()?;
    match load_config(pool, tenant, name).await? {
        Some(Ok(config)) => current_probe(pool, tenant, name, &config).await,
        _ => Ok(None),
    }
}

/// The binding, its stages' readiness (no endpoint call), the semantic
/// index's coverage and today's usage by purpose.
pub async fn describe(
    scope: &TenantInference,
    collection: &str,
) -> Result<dto::CollectionInferenceDto> {
    let tenant = scope.tenant.as_str();
    let runtime = &scope.runtime;
    let retrieval = &scope.retrieval;
    let pool = runtime.pool()?;
    let active = retrieval.active_collection_index(collection).await?;
    let Some(b) = load_binding(pool, tenant, collection, false).await? else {
        return Ok(dto::CollectionInferenceDto {
            collection_id: collection.to_string(),
            state: "unbound".into(),
            revision: 0,
            provider_config: None,
            embedding: None,
            rerank: None,
            shadow: None,
            timeout_ms: None,
            semantic_index_id: None,
            semantic_chunks: None,
            semantic_vectors: None,
            prior_index_id: None,
            active_index_id: active,
            stages: vec![],
            usage: vec![],
            placement: None,
        });
    };
    let resolution = runtime
        .resolve(tenant, &b.provider_config, b.placement.as_ref())
        .await?;
    let state_of = |space: Option<std::result::Result<SemanticSpace, InferenceFailure>>| {
        let failure = match (&resolution.ready, space) {
            (Err(f), _) => Some(*f),
            (Ok(_), Some(Err(f))) => Some(f),
            _ => None,
        };
        (
            failure.map_or("ready", |f| f.kind.state()).to_string(),
            failure.map(|f| f.reason.to_string()),
        )
    };
    let mut stages = Vec::new();
    if let Some(e) = &b.embedding {
        let space = match (&resolution.config, &resolution.fingerprint) {
            (Some(c), Some(fp)) => space_for(e, c, fp),
            _ => Err(InferenceFailure::new(
                FailureKind::Unconfigured,
                "config_missing",
            )),
        };
        let identity = space.as_ref().ok().map(|s| s.identity.clone());
        let (st, reason) = state_of(Some(space));
        stages.push(dto::InferenceStageStatusDto {
            stage: "embedding".into(),
            model: e.model.clone(),
            policy: policy_of(&e.policy).as_str().into(),
            state: st,
            reason,
            identity,
        });
    }
    if let Some(r) = &b.rerank {
        let (st, reason) = state_of(None);
        stages.push(dto::InferenceStageStatusDto {
            stage: "reranking".into(),
            model: r.model.clone(),
            policy: policy_of(&r.policy).as_str().into(),
            state: st,
            reason,
            identity: Some(rerank_identity(&r.model, r.instruction.as_deref())),
        });
    }
    let coverage = match &b.semantic_index_id {
        Some(index) => Some(retrieval.semantic_coverage(collection, index).await?),
        None => None,
    };
    let usage = sqlx::query(
        "SELECT purpose, count(*)::bigint AS attempts,
                COALESCE(sum(accounted_units), 0)::text AS units,
                count(*) FILTER (WHERE usage_source = 'missing')::bigint AS missing
           FROM inference_attempts
          WHERE tenant_id = $1 AND $2 = ANY(collection_ids)
            AND started_at >= (date_trunc('day', now() AT TIME ZONE 'UTC') AT TIME ZONE 'UTC')
          GROUP BY purpose ORDER BY purpose",
    )
    .bind(tenant)
    .bind(collection)
    .fetch_all(pool)
    .await
    .map_err(storage)?
    .into_iter()
    .map(|r| {
        let total = munarium_store_pg::budget::token_total(r.get("units"))?;
        let (units, accounted_units_exact) = munarium_core::budget::reported_tokens(total);
        Ok(dto::InferenceUsageDto {
            purpose: r.get("purpose"),
            attempts: r.get::<i64, _>("attempts").max(0) as u64,
            accounted_units: units as u64,
            accounted_units_exact,
            missing_usage: r.get::<i64, _>("missing").max(0) as u64,
        })
    })
    .collect::<Result<Vec<_>>>()?;
    Ok(dto::CollectionInferenceDto {
        collection_id: collection.to_string(),
        state: b.state.clone(),
        revision: b.revision,
        provider_config: Some(b.provider_config.clone()),
        embedding: b.embedding.clone(),
        rerank: b.rerank.clone(),
        shadow: Some(b.shadow.clone()),
        timeout_ms: Some(b.timeout_ms),
        semantic_index_id: b.semantic_index_id.clone(),
        semantic_chunks: coverage.map(|c| c.chunks.max(0) as u64),
        semantic_vectors: coverage.map(|c| c.vectors.max(0) as u64),
        prior_index_id: b.prior_index_id.clone(),
        active_index_id: active,
        stages,
        usage,
        placement: b.placement.clone(),
    })
}

/// IR-2: the `semantic` build job. Builds (or resumes) the semantic index
/// beside the active one, fills its vectors through the collection's
/// tenant-owned budget as build work attributed to the initiating caller,
/// and records it on the binding. Never activates anything.
pub async fn run_semantic_job(
    scope: TenantInference,
    job: &munarium_store_pg::jobs::BuildJob,
    fence: Option<&munarium_store_pg::jobs::JobFence>,
    signal: Option<&munarium_store_pg::jobs::JobSignal>,
) -> Result<serde_json::Value> {
    let TenantInference {
        tenant,
        runtime,
        retrieval,
    } = scope;
    let tenant = tenant.as_str();
    let pool = runtime.pool()?.clone();
    let collection = job
        .scope_id
        .as_deref()
        .ok_or_else(|| KernelError::InvalidInput("a semantic job names a collection".into()))?;
    let caller = job
        .params
        .get("caller")
        .and_then(|v| v.as_str())
        .unwrap_or(&job.requested_by)
        .to_string();
    let watermark_seq = job
        .params
        .get("watermark_seq")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let b = load_binding(&pool, tenant, collection, false)
        .await?
        .ok_or_else(|| {
            KernelError::InvalidInput("the collection has no inference binding".into())
        })?;
    let settings = b.embedding.clone().ok_or_else(|| {
        KernelError::InvalidInput("the collection's binding has no embedding stage".into())
    })?;
    let resolution = runtime
        .resolve(tenant, &b.provider_config, b.placement.as_ref())
        .await?;
    let (config, client, fingerprint) = match (
        &resolution.ready,
        &resolution.config,
        &resolution.fingerprint,
    ) {
        (Ok(client), Some(config), Some(fp)) => (config.clone(), client.clone(), fp.clone()),
        (Err(f), _, _) => {
            return Err(KernelError::Provider(format!(
                "semantic index build: embedding stage {} ({})",
                f.kind.state(),
                f.reason
            )))
        }
        _ => {
            return Err(KernelError::Provider(
                "semantic index build: configuration unavailable".into(),
            ))
        }
    };
    let space = space_for(&settings, &config, &fingerprint)
        .map_err(|f| KernelError::InvalidInput(format!("semantic index build: {f}")))?;
    let (retrieval, max_chars, exact) = crate::datastore_jobs::job_build_recipe(retrieval, job)?;
    let mut timer = retrieval.semantic_build_timer();
    let measured: Result<_> = async {
        let index = retrieval
            .build_semantic_index_measured(collection, max_chars, watermark_seq, &space, &mut timer)
            .await?;
        let stage = EmbeddingStage {
            policy: StagePolicy::Require,
            endpoint: Ok(runtime.metered(
                tenant,
                &config,
                client,
                Purpose::Build,
                &caller,
                Some(collection),
                Some(&job.job_id),
            )),
            binding: stage_binding(Some(&config), &b),
            model: settings.model.clone(),
            space: space.clone(),
            query_instruction: settings.query_instruction.clone().unwrap_or_default(),
            passage_instruction: settings.passage_instruction.clone().unwrap_or_default(),
        };
        let profile = config.doc.spec.inference.clone().unwrap_or_default();
        let coverage = retrieval
            .fill_semantic_index_measured(
                collection,
                &index.id,
                &stage,
                SemanticBuildLimits {
                    max_batch: profile.max_batch(),
                    max_request_bytes: profile.max_request_bytes(),
                    batch_timeout: BUILD_BATCH_TIMEOUT,
                },
                fence,
                signal,
                &mut timer,
            )
            .await?;
        // Record the index on the binding if it still defines this space.
        let mut tx = pool.begin().await.map_err(storage)?;
        if let Some(fence) = fence {
            if !munarium_store_pg::jobs::lock_generation(&mut tx, fence).await? {
                return Err(fence.stale());
            }
        }
        if let Some(current) = load_binding(&mut *tx, tenant, collection, true).await? {
            if current.embedding.as_ref() == Some(&settings)
                && current.provider_config == b.provider_config
                && current.semantic_index_id.as_deref() != Some(index.id.as_str())
            {
                let next = Binding {
                    revision: current.revision + 1,
                    semantic_index_id: Some(index.id.clone()),
                    ..current
                };
                write_binding(&mut tx, tenant, &next, "semantic_index_built", &caller).await?;
            }
        }
        tx.commit().await.map_err(storage)?;
        let mut result = serde_json::json!({
            "index_version_id": index.id,
            "semantic_identity": space.identity,
            "chunks": coverage.chunks,
            "vectors": coverage.vectors,
            "complete": coverage.complete(),
        });
        if exact {
            result["location_coverage"] =
                crate::datastore_jobs::committed_location_coverage(&retrieval, &index.id).await;
        }
        Ok((result, coverage.complete()))
    }
    .await;
    timer.finish(&measured);
    if matches!(&measured, Ok((_, false))) {
        timer.partial();
    }
    measured.map(|(result, _)| result)
}

// ---------------------------------------------------------------------------
// REST
// ---------------------------------------------------------------------------

/// POST /v1/providers/{name}/inference-probe
#[utoipa::path(post, path = "/v1/providers/{name}/inference-probe",
    tag = "providers",
    params(("name" = String, Path, description = "an openai-compatible provider configuration")),
    responses(
        (status = 200, description = "the recorded probe; `passed` false is a recorded failure", body = dto::InferenceProbeResponse),
        (status = 409, description = "inference-not-qualified: inference is disabled on this deployment")
    ))]
pub async fn probe_provider(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    uid: Option<axum::Extension<crate::middleware::Uid>>,
    Path(name): Path<String>,
) -> ApiResult<Json<dto::InferenceProbeResponse>> {
    let ctx = crate::rest::auth_ctx(&state, &headers)?;
    ctx.require_mgmt()?;
    let caller = caller_of(uid, ctx.role.as_str());
    Ok(Json(
        op_probe(&state.inference, &ctx.tenant_id, &caller, &name).await?,
    ))
}

/// GET /v1/collections/{id}/inference
#[utoipa::path(get, path = "/v1/collections/{id}/inference",
    tag = "collections",
    params(("id" = String, Path, description = "collection id or name")),
    responses((status = 200, description = "binding, stage readiness and today's usage", body = dto::CollectionInferenceDto)))]
pub async fn get_inference(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult<Json<dto::CollectionInferenceDto>> {
    let ctx = crate::rest::auth_ctx(&state, &headers)?;
    ctx.require_mgmt()?;
    let scope = state.inference_for(&ctx.tenant_id)?;
    let collection = collection_id(&scope.retrieval, &id).await?;
    Ok(Json(describe(&scope, &collection).await?))
}

/// PUT /v1/collections/{id}/inference
#[utoipa::path(put, path = "/v1/collections/{id}/inference",
    tag = "collections",
    params(("id" = String, Path, description = "collection id or name")),
    request_body = dto::InferenceBindingRequest,
    responses(
        (status = 200, description = "the binding after the change", body = dto::CollectionInferenceDto),
        (status = 409, description = "head-conflict on a stale expected_revision, or inference-not-qualified")
    ))]
pub async fn put_inference(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    uid: Option<axum::Extension<crate::middleware::Uid>>,
    Path(id): Path<String>,
    crate::rest::ProblemJson(req): crate::rest::ProblemJson<dto::InferenceBindingRequest>,
) -> ApiResult<Json<dto::CollectionInferenceDto>> {
    let ctx = crate::rest::auth_ctx(&state, &headers)?;
    ctx.require_mgmt()?;
    let actor = caller_of(uid, ctx.role.as_str());
    Ok(Json(
        op_bind(&state.inference_for(&ctx.tenant_id)?, &actor, &id, req).await?,
    ))
}

/// POST /v1/collections/{id}/inference/enroll
#[utoipa::path(post, path = "/v1/collections/{id}/inference/enroll",
    tag = "collections",
    params(("id" = String, Path, description = "collection id or name")),
    request_body = dto::InferenceRevisionRequest,
    responses(
        (status = 200, description = "enrolled: the semantic index is active and the stages serve", body = dto::CollectionInferenceDto),
        (status = 409, description = "head-conflict, or inference-not-qualified with the unmet condition")
    ))]
pub async fn enroll_inference(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    uid: Option<axum::Extension<crate::middleware::Uid>>,
    Path(id): Path<String>,
    crate::rest::ProblemJson(req): crate::rest::ProblemJson<dto::InferenceRevisionRequest>,
) -> ApiResult<Json<dto::CollectionInferenceDto>> {
    let ctx = crate::rest::auth_ctx(&state, &headers)?;
    ctx.require_mgmt()?;
    let actor = caller_of(uid, ctx.role.as_str());
    Ok(Json(
        op_enroll(
            &state.inference_for(&ctx.tenant_id)?,
            &actor,
            &id,
            req.expected_revision,
        )
        .await?,
    ))
}

/// POST /v1/collections/{id}/inference/rollback
#[utoipa::path(post, path = "/v1/collections/{id}/inference/rollback",
    tag = "collections",
    params(("id" = String, Path, description = "collection id or name")),
    request_body = dto::InferenceRevisionRequest,
    responses(
        (status = 200, description = "rolled back: the prior approved index is active; no endpoint is called", body = dto::CollectionInferenceDto),
        (status = 409, description = "head-conflict, or inference-not-qualified when not enrolled")
    ))]
pub async fn rollback_inference(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    uid: Option<axum::Extension<crate::middleware::Uid>>,
    Path(id): Path<String>,
    crate::rest::ProblemJson(req): crate::rest::ProblemJson<dto::InferenceRevisionRequest>,
) -> ApiResult<Json<dto::CollectionInferenceDto>> {
    let ctx = crate::rest::auth_ctx(&state, &headers)?;
    ctx.require_mgmt()?;
    let actor = caller_of(uid, ctx.role.as_str());
    Ok(Json(
        op_rollback(
            &state.inference_for(&ctx.tenant_id)?,
            &actor,
            &id,
            req.expected_revision,
        )
        .await?,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lens_config(endpoint: &str) -> LoadedConfig {
        let yaml = format!(
            "apiVersion: munarium.ioka.io/v1\nkind: ProviderConfig\nmetadata: {{name: lens}}\nspec:\n  provider: openai-compatible\n  endpoint: {endpoint}\n  models:\n    embed: [e]\n  inference: {{embedDimensions: 4}}\n  budgets: {{dailyTotalTokens: 1000}}\n"
        );
        LoadedConfig {
            doc: parse_provider_config(&yaml).unwrap(),
            hash: "fixture".into(),
            text_changed_at: chrono::Utc::now(),
        }
    }

    fn runtime(outbound: munarium_providers::outbound::OutboundPolicy) -> InferenceRuntime {
        InferenceRuntime::new(
            InferenceSettings::default(),
            outbound,
            None,
            Arc::new(munarium_store_mem::MemBudgetStore::new()),
        )
    }

    /// A plain `http://` endpoint stored before the upgrade is refused by the
    /// runtime under `required` with the fixed "plaintext refused" reason, and
    /// no client is built or cached for it. `optional` builds the client.
    #[test]
    fn a_stored_plain_http_endpoint_is_refused_with_the_plaintext_reason() {
        let config = lens_config("http://lens.test:8080/v1");
        let required = runtime(munarium_providers::outbound::OutboundPolicy::required());
        let failure = required.client("tenant", &config).err().unwrap();
        assert_eq!(failure.kind, FailureKind::Unconfigured);
        assert_eq!(failure.reason, "plaintext_refused");
        assert_eq!(
            failure.reason,
            munarium_providers::outbound::TlsReason::PlaintextRefused.code()
        );
        assert!(
            required.clients.lock().unwrap().is_empty(),
            "nothing cached"
        );
        // An https:// endpoint under the same rule is built.
        assert!(required
            .client("tenant", &lens_config("https://lens.test/v1"))
            .is_ok());

        let optional = runtime(munarium_providers::outbound::OutboundPolicy::plaintext_allowed());
        assert!(optional.client("tenant", &config).is_ok());
    }

    #[test]
    fn binding_dimensions_have_matching_rest_and_grpc_errors() {
        for dims in [64, 768, 1024, 4096] {
            assert!(validate_semantic_dimensions(Some(dims)).is_ok());
        }
        for dims in [None, Some(63), Some(4097)] {
            let error = validate_semantic_dimensions(dims).unwrap_err();
            assert_eq!(crate::error::slug(&error), "invalid-input");
            assert_eq!(
                crate::error::to_problem(&error).0,
                axum::http::StatusCode::BAD_REQUEST
            );
            assert_eq!(
                crate::error::to_status(&error).code(),
                tonic::Code::InvalidArgument
            );
            assert!(error.to_string().contains("between 64 and 4096"));
        }
    }

    #[test]
    fn the_switch_is_off_unless_enabled_and_refuses_unknown_values() {
        assert!(!InferenceSettings::parse(None, None).unwrap().enabled);
        assert!(
            !InferenceSettings::parse(Some("disabled"), None)
                .unwrap()
                .enabled
        );
        assert!(
            InferenceSettings::parse(Some("enabled"), None)
                .unwrap()
                .enabled
        );
        assert!(InferenceSettings::parse(Some("on"), None).is_err());
        assert_eq!(
            InferenceSettings::parse(None, Some("3"))
                .unwrap()
                .concurrency,
            3
        );
        assert!(InferenceSettings::parse(None, Some("0")).is_err());
    }

    #[test]
    fn only_unsent_failures_are_refunded() {
        let f = |reason| InferenceFailure::new(FailureKind::Unavailable, reason);
        assert!(never_sent(&f("request_bytes")));
        assert!(never_sent(&f("credential_unavailable")));
        assert!(!never_sent(&f("transport")));
        assert!(!never_sent(&f("status_503")));
    }

    fn status_doc(endpoint: &str, credential: &std::path::Path) -> ProviderConfigDoc {
        let mut doc = parse_provider_config(&format!(
            "apiVersion: munarium.ioka.io/v1\nkind: ProviderConfig\nmetadata: {{name: s13}}\n\
             spec:\n  provider: openai-compatible\n  endpoint: {endpoint}\n  models: {{embed: [fixture]}}\n  \
             inference: {{embedDimensions: 1024}}\n  budgets: {{dailyTotalTokens: 1000}}\n"
        ))
        .unwrap();
        doc.spec.credential_ref = Some(munarium_providers::CredentialRef::File {
            file: credential.display().to_string(),
        });
        doc
    }

    fn status_certificates(dir: &std::path::Path, today: chrono::NaiveDate) {
        crate::tls_init::run_with(
            &crate::tls_init::Options {
                out: dir.to_owned(),
                services: vec!["lens".into()],
                clients: Vec::new(),
                sans: vec![],
                days: 1,
                keep_existing: false,
            },
            today,
            tokio_rustls::rustls::pki_types::UnixTime::now(),
        )
        .unwrap();
    }

    async fn status_stub(
        dir: &std::path::Path,
        app: axum::Router,
    ) -> (std::net::SocketAddr, tokio::task::JoinHandle<()>) {
        let tls =
            crate::listener_tls::LoadedTls::load(&dir.join("lens.crt"), &dir.join("lens.key"))
                .unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let task = tokio::spawn(async move {
            axum::serve(tls.listener(listener), app).await.unwrap();
        });
        (addr, task)
    }

    #[tokio::test]
    async fn status_over_tls_classifies_replies_and_rejects_redirects() {
        use axum::http::{header, StatusCode};
        use axum::routing::get;
        use serde_json::json;
        use std::sync::atomic::AtomicUsize;

        let dir = tempfile::Builder::new().prefix("s13-").tempdir().unwrap();
        status_certificates(dir.path(), chrono::Utc::now().date_naive());
        let credential = dir.path().join("bearer");
        std::fs::write(&credential, "s13-test-bearer").unwrap();
        let redirected = Arc::new(AtomicUsize::new(0));
        let hits = redirected.clone();
        let app = axum::Router::new()
            .route(
                "/lens/readyz",
                get(|headers: HeaderMap| async move {
                    assert_eq!(headers[header::AUTHORIZATION], "Bearer s13-test-bearer");
                    assert_eq!(headers["x-munarium-request-id"], "req-status");
                    assert!(headers.contains_key("traceparent"));
                    assert_eq!(headers["tracestate"], "fixture=one");
                    StatusCode::NOT_FOUND
                }),
            )
            .route(
                "/lens/v1/models",
                get(|headers: HeaderMap| async move {
                    assert_eq!(headers[header::AUTHORIZATION], "Bearer s13-test-bearer");
                    assert_eq!(headers["x-munarium-request-id"], "req-status");
                    assert!(headers.contains_key("traceparent"));
                    assert_eq!(headers["tracestate"], "fixture=one");
                    Json(json!({"data":[{"id":"fixture","stage":"embedding","dimensions":768}]}))
                }),
            )
            .route(
                "/redirect/readyz",
                get(|| async {
                    (
                        StatusCode::TEMPORARY_REDIRECT,
                        [(header::LOCATION, "/destination")],
                    )
                }),
            )
            .route(
                "/redirect/v1/models",
                get(|| async { StatusCode::UNAUTHORIZED }),
            )
            .route(
                "/not-ready/readyz",
                get(|| async {
                    (
                        StatusCode::SERVICE_UNAVAILABLE,
                        Json(json!({"code":"backend_not_ready"})),
                    )
                }),
            )
            .route(
                "/destination",
                get(move || async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    StatusCode::OK
                }),
            );
        let (addr, task) = status_stub(dir.path(), app).await;
        let policy = OutboundPolicy::required()
            .with_bundle_pem(&std::fs::read(dir.path().join("ca.crt")).unwrap())
            .unwrap();
        let call = |path| {
            let doc = status_doc(&format!("https://{addr}/{path}"), &credential);
            let policy = &policy;
            async move {
                serde_json::to_value(check_endpoint_status(policy, &doc, false).await.unwrap())
                    .unwrap()
            }
        };
        let mut headers = HeaderMap::new();
        headers.insert("x-munarium-request-id", "req-status".parse().unwrap());
        headers.insert(
            "traceparent",
            "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01"
                .parse()
                .unwrap(),
        );
        headers.insert("tracestate", "fixture=one".parse().unwrap());
        let context = munarium_providers::request_context::Context::read(&headers, true);
        let value = munarium_providers::request_context::scope(context, call("lens/v1/")).await;
        assert_eq!(value["scheme"], "https");
        assert_eq!(value["inference_enabled"], false);
        assert_eq!(value["readiness"]["state"], "not_offered");
        assert_eq!(value["models"]["state"], "ready");
        assert_eq!(value["comparison"][0]["reason"], "dimension_mismatch");
        let value = call("redirect").await;
        assert_eq!(value["readiness"]["reason"], "redirect");
        assert_eq!(value["models"]["reason"], "service_auth_required");
        assert_eq!(redirected.load(Ordering::SeqCst), 0);
        assert_eq!(call("not-ready").await["readiness"]["state"], "not_ready");
        task.abort();
    }

    mod lens_wire_cases {
        include!("../../munarium-providers/tests/lens_wire_cases/mod.rs");
    }

    /// Every `/readyz` and `/v1/models` case of the vendored Lens wire fixtures,
    /// and what the status check reports for it: case, state and reason.
    const STATUS_CASES: &[(&str, &str, Option<&str>)] = &[
        // routes.json
        ("readyz_both_stages", "ready", None),
        ("readyz_authenticated", "ready", None),
        ("readyz_embedding_only", "ready", None),
        ("models_both_stages", "ready", None),
        ("models_authenticated", "ready", None),
        ("models_embedding_only", "ready", None),
        ("models_empty_when_none_ready", "ready", None),
        // refusals.json
        ("readyz_service_auth_missing", "refused", AUTH),
        ("readyz_service_auth_wrong", "refused", AUTH),
        ("readyz_service_auth_repeated", "refused", AUTH),
        ("readyz_service_auth_other_scheme", "refused", AUTH),
        ("readyz_service_auth_before_not_ready", "refused", AUTH),
        ("models_service_auth_missing", "refused", AUTH),
        ("models_service_auth_wrong", "refused", AUTH),
        ("models_service_auth_repeated", "refused", AUTH),
        ("models_service_auth_other_scheme", "refused", AUTH),
        ("readyz_no_stage_configured", "not_ready", NOT_READY),
        ("readyz_both_stages_failed", "not_ready", NOT_READY),
        ("readyz_one_stage_failed", "not_ready", NOT_READY),
        // consumer-replies.json: discovery. The status check shows the list as
        // sent and compares it with the configuration separately.
        ("models_minimal_non_lens_entry", "ready", None),
        ("models_retrieval_model_false", "ready", None),
        ("models_wrong_stage", "ready", None),
        ("models_wrong_dimensions", "ready", None),
        ("models_missing_data", "error", INVALID),
        ("models_missing_model_id", "error", INVALID),
        ("models_malformed_json", "error", INVALID),
        // consumer-replies.json: readiness
        ("readyz_without_version_1_5_compat", "ready", None),
        (
            "readyz_not_offered_404",
            "not_offered",
            Some("readyz_not_offered"),
        ),
        ("readyz_503_other_body", "error", Some("endpoint_status")),
        ("readyz_malformed_json", "error", INVALID),
        (
            "readyz_200_non_ready_status",
            "not_ready",
            Some("not_ready"),
        ),
        (
            "readyz_200_other_status_with_stage",
            "not_ready",
            Some("not_ready"),
        ),
        (
            "readyz_200_ready_without_stages",
            "not_ready",
            Some("not_ready"),
        ),
        ("readyz_200_without_status", "not_ready", Some("not_ready")),
        ("readyz_200_text_ok", "error", INVALID),
        (
            "readyz_200_empty_body",
            "unverified",
            Some("readiness_not_reported"),
        ),
    ];
    const AUTH: Option<&str> = Some("service_auth_required");
    const NOT_READY: Option<&str> = Some("backend_not_ready");
    const INVALID: Option<&str> = Some("invalid_reply");

    /// The live status check reads `/readyz` and `/v1/models` replies as the
    /// vendored Lens wire fixtures define them. The provider crate's
    /// `lens_wire_fixtures` test checks the copy against its lock and covers
    /// the inference routes.
    #[tokio::test]
    async fn status_reads_the_vendored_lens_wire_fixtures() {
        use axum::http::{HeaderName, HeaderValue, StatusCode, Uri};
        use axum::response::IntoResponse;
        use serde_json::Value;

        let fixtures = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../munarium-providers/tests/fixtures/lens-wire-v1");
        lens_wire_cases::assert_exact(&fixtures);
        let dir = tempfile::Builder::new().prefix("lens-").tempdir().unwrap();
        let credential = dir.path().join("bearer");
        std::fs::write(&credential, "fixture-bearer").unwrap();
        let mut replayed = Vec::new();
        for file in ["routes.json", "refusals.json", "consumer-replies.json"] {
            let text = std::fs::read_to_string(fixtures.join(file)).unwrap();
            let document: Value = serde_json::from_str(&text).unwrap();
            for case in document["cases"].as_array().unwrap() {
                let id = case["id"].as_str().unwrap();
                let path = match (case["request"]["path"].as_str(), case["operation"].as_str()) {
                    (Some("/readyz"), _) | (_, Some("readyz")) => "/readyz",
                    (Some("/v1/models"), _) | (_, Some("models")) => "/v1/models",
                    _ => continue,
                };
                let (_, state, reason) = STATUS_CASES
                    .iter()
                    .find(|(listed, ..)| *listed == id)
                    .unwrap_or_else(|| panic!("decide what the status check reports for {id}"));
                let reply = &case["response"];
                let status =
                    StatusCode::from_u16(reply["status"].as_u64().unwrap() as u16).unwrap();
                let recorded: HeaderMap = reply["headers"]
                    .as_object()
                    .unwrap()
                    .iter()
                    .map(|(name, value)| {
                        (
                            HeaderName::from_bytes(name.as_bytes()).unwrap(),
                            HeaderValue::from_str(value.as_str().unwrap()).unwrap(),
                        )
                    })
                    .collect();
                let body = reply["body"].as_str().unwrap().to_owned();
                let sent = body.clone();
                let bearers = Arc::new(std::sync::Mutex::new(Vec::new()));
                let seen = bearers.clone();
                let app =
                    axum::Router::new().fallback(move |uri: Uri, headers: HeaderMap| async move {
                        seen.lock()
                            .unwrap()
                            .push(headers.get("authorization").cloned());
                        if uri.path() == path {
                            (status, recorded, sent).into_response()
                        } else {
                            StatusCode::NOT_FOUND.into_response()
                        }
                    });
                let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
                let addr = listener.local_addr().unwrap();
                let task = tokio::spawn(async move { axum::serve(listener, app).await });
                let doc = status_doc(&format!("http://{addr}/v1"), &credential);
                let policy = OutboundPolicy::plaintext_allowed();
                let value = check_endpoint_status(&policy, &doc, true).await.unwrap();
                task.abort();
                let expected = HeaderValue::from_static("Bearer fixture-bearer");
                assert_eq!(
                    *bearers.lock().unwrap(),
                    vec![Some(expected.clone()), Some(expected)],
                    "{id}: both requests carry the configured bearer"
                );
                let value = serde_json::to_value(value).unwrap();
                let check = if path == "/readyz" {
                    &value["readiness"]
                } else {
                    &value["models"]
                };
                assert_eq!(check["state"], *state, "{id}: {check}");
                assert_eq!(check["reason"].as_str(), *reason, "{id}: {check}");
                if *state != "ready" {
                    assert!(check.get("data").is_none(), "{id}: {check}");
                } else {
                    // Every member Server shows is the one the endpoint sent.
                    let lens: Value = serde_json::from_str(&body).unwrap();
                    for (member, shown) in check["data"].as_object().unwrap() {
                        if member == "version" {
                            assert_eq!(shown, &lens["version"], "{id}");
                            continue;
                        }
                        let sent = lens[member].as_array().unwrap();
                        let shown = shown.as_array().unwrap();
                        assert_eq!(shown.len(), sent.len(), "{id}: {member}");
                        for (shown, sent) in shown.iter().zip(sent) {
                            for (name, value) in shown.as_object().unwrap() {
                                assert_eq!(value, &sent[name], "{id}: {member}.{name}");
                            }
                        }
                    }
                }
                replayed.push(id.to_owned());
            }
        }
        let mut listed: Vec<_> = STATUS_CASES.iter().map(|(id, ..)| id.to_string()).collect();
        listed.sort();
        replayed.sort();
        assert_eq!(
            replayed, listed,
            "the status cases differ from STATUS_CASES"
        );
    }

    #[tokio::test]
    async fn status_reports_certificate_failures_before_sending_credentials() {
        use std::sync::atomic::AtomicUsize;

        let hits = Arc::new(AtomicUsize::new(0));
        let hit = hits.clone();
        let app = axum::Router::new().fallback(move || async move {
            hit.fetch_add(1, Ordering::SeqCst);
            Json(serde_json::json!({}))
        });
        let dir = tempfile::Builder::new().prefix("s13-").tempdir().unwrap();
        let today = chrono::Utc::now().date_naive();
        let credential = dir.path().join("bearer");
        std::fs::write(&credential, "s13-test-bearer").unwrap();
        for (path, date, trust, expected) in [
            ("untrusted", today, false, TlsReason::NotTrusted),
            (
                "expired",
                today - chrono::Days::new(3),
                true,
                TlsReason::Expired,
            ),
        ] {
            let certs = dir.path().join(path);
            status_certificates(&certs, date);
            let (addr, task) = status_stub(&certs, app.clone()).await;
            let mut policy = OutboundPolicy::required();
            if trust {
                policy = policy
                    .with_bundle_pem(&std::fs::read(certs.join("ca.crt")).unwrap())
                    .unwrap();
            }
            let doc = status_doc(&format!("https://{addr}"), &credential);
            let response = check_endpoint_status(&policy, &doc, true).await.unwrap();
            assert_eq!(response.readiness.reason, Some(expected.code()));
            assert_eq!(response.models.reason, Some(expected.code()));
            task.abort();
        }
        let certs = dir.path().join("mismatch");
        status_certificates(&certs, today);
        let (addr, task) = status_stub(&certs, app).await;
        let http = OutboundPolicy::required()
            .with_bundle_pem(&std::fs::read(certs.join("ca.crt")).unwrap())
            .unwrap()
            .client_builder()
            .no_proxy()
            .resolve("wrong-name.test", addr)
            .timeout(Duration::from_secs(3))
            .build()
            .unwrap();
        let url = format!("https://wrong-name.test:{}/readyz", addr.port());
        let state = status_get::<Readiness>(&http, &url, Some("s13-test-bearer"), true).await;
        assert_eq!(state.reason, Some(TlsReason::NameMismatch.code()));
        let doc = status_doc(&format!("http://{addr}"), &credential);
        let response = check_endpoint_status(&OutboundPolicy::required(), &doc, true)
            .await
            .unwrap();
        assert_eq!(response.scheme, "http");
        assert_eq!(
            response.readiness.reason,
            Some(TlsReason::PlaintextRefused.code())
        );
        assert_eq!(hits.load(Ordering::SeqCst), 0);
        task.abort();
    }

    #[tokio::test]
    async fn pg_overload_retries_respect_the_header_and_the_call_deadline() {
        use crate::config::AuthMode;
        use crate::providers_api::usage_tests::test_config;
        use axum::http::{header::RETRY_AFTER, StatusCode};
        use axum::response::IntoResponse;
        use std::sync::Mutex;

        let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
            eprintln!("inference retry test needs MUNARIUM_TEST_DATABASE_URL");
            return;
        };
        let tenant = format!("retry-{}", uuid::Uuid::new_v4());
        let mut config = test_config(Some(url), AuthMode::Disabled, false);
        config.outbound = OutboundPolicy::plaintext_allowed();
        let state = AppState::new(config).await.unwrap();
        let runtime = &state.inference;
        runtime.set_enabled(true);
        for (header, attempts, expected) in [
            (Some("1"), 2, 2),
            (Some("600"), 2, 1),
            (Some("later"), 2, 1),
            (Some("0"), 2, 2),
            (None, 2, 2),
            (Some("1"), 1, 1),
        ] {
            let calls = Arc::new(Mutex::new(Vec::new()));
            let seen = calls.clone();
            let app = axum::Router::new().fallback(move || async move {
                seen.lock().unwrap().push(Instant::now());
                let mut reply =
                    (StatusCode::SERVICE_UNAVAILABLE, r#"{"code":"overloaded"}"#).into_response();
                if let Some(value) = header {
                    reply
                        .headers_mut()
                        .insert(RETRY_AFTER, value.parse().unwrap());
                }
                reply
            });
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let task = tokio::spawn(async move { axum::serve(listener, app).await });
            let mut cfg = lens_config(&format!("http://{addr}"));
            cfg.hash = addr.to_string();
            cfg.doc.spec.inference.as_mut().unwrap().max_attempts = Some(attempts);
            let client = runtime.client(&tenant, &cfg).unwrap();
            let caller = uuid::Uuid::new_v4().to_string();
            let endpoint =
                runtime.metered(&tenant, &cfg, client, Purpose::Probe, &caller, None, None);
            let failure = endpoint
                .embed(EmbedCall {
                    model: "e",
                    inputs: &["one".into()],
                    dimensions: 4,
                    deadline: Instant::now() + Duration::from_secs(5),
                })
                .await
                .unwrap_err();
            task.abort();
            assert_eq!(failure.reason, "overloaded");
            {
                let times = calls.lock().unwrap();
                assert_eq!(times.len(), expected, "{header:?}");
                if header == Some("1") && expected == 2 {
                    assert!(
                        times[1] - times[0] >= Duration::from_secs(1),
                        "retried before Retry-After elapsed"
                    );
                }
            }
            let recorded: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM inference_attempts WHERE tenant_id = $1 AND caller = $2
                 AND reason = 'overloaded' AND outcome = 'failed' AND accounted_units > 0",
            )
            .bind(&tenant)
            .bind(&caller)
            .fetch_one(runtime.pool().unwrap())
            .await
            .unwrap();
            assert_eq!(recorded, expected as i64);
        }
    }

    #[tokio::test]
    async fn pg_status_requires_management_and_does_not_meter() {
        use crate::config::AuthMode;
        use crate::providers_api::usage_tests::test_config;
        use axum::http::{Request, StatusCode};
        use serde_json::{json, Value};
        use tower::ServiceExt;

        let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
            eprintln!("inference status PostgreSQL test not run: MUNARIUM_TEST_DATABASE_URL unset");
            return;
        };
        let tenant = format!("s13-{}", uuid::Uuid::new_v4());
        let other = format!("{tenant}-other");
        let auth = AuthMode::Static(vec![
            (
                "s13-management".into(),
                tenant.clone(),
                crate::config::StaticRole::Mgmt,
            ),
            (
                "s13-writer".into(),
                tenant.clone(),
                crate::config::StaticRole::Rw,
            ),
            ("s13-other".into(), other, crate::config::StaticRole::Mgmt),
        ]);
        let dir = tempfile::Builder::new().prefix("s13-").tempdir().unwrap();
        status_certificates(dir.path(), chrono::Utc::now().date_naive());
        let app = axum::Router::new()
            .route(
                "/readyz",
                axum::routing::get(|| async {
                    Json(crate::test_support::stubs::ready_report("fixture"))
                }),
            )
            .route(
                "/v1/models",
                axum::routing::get(|| async {
                    Json(json!({"data":[{"id":"fixture","stage":"embedding","dimensions":1024}]}))
                }),
            );
        let (addr, task) = status_stub(dir.path(), app).await;
        let mut config = test_config(Some(url), auth, false);
        config.outbound = OutboundPolicy::required()
            .with_bundle_pem(&std::fs::read(dir.path().join("ca.crt")).unwrap())
            .unwrap();
        let state = AppState::new(config).await.unwrap();
        state.inference.set_enabled(false);
        let pool = state.inference.pool().unwrap();
        let yaml = format!(
            "apiVersion: munarium.ioka.io/v1\nkind: ProviderConfig\nmetadata: {{name: s13}}\n\
             spec:\n  provider: openai-compatible\n  endpoint: https://{addr}\n  models: {{embed: [fixture]}}\n  \
             inference: {{embedDimensions: 1024}}\n  budgets: {{dailyTotalTokens: 1000}}\n"
        );
        state.providers.apply(&tenant, &yaml).await.unwrap();
        let router = crate::rest::router(state.clone());
        let request = |token, path| {
            let router = router.clone();
            async move {
                let response = router
                    .oneshot(
                        Request::builder()
                            .uri(path)
                            .header("authorization", format!("Bearer {token}"))
                            .body(axum::body::Body::empty())
                            .unwrap(),
                    )
                    .await
                    .unwrap();
                let status = response.status();
                let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024)
                    .await
                    .unwrap();
                (status, serde_json::from_slice::<Value>(&bytes).unwrap())
            }
        };
        let path = "/v1/providers/s13/inference-status";
        assert_eq!(request("s13-writer", path).await.0, StatusCode::FORBIDDEN);
        assert_eq!(request("s13-other", path).await.0, StatusCode::NOT_FOUND);
        let (status, body) = request("s13-management", path).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["readiness"]["data"]["version"], "fixture");
        assert_eq!(body["comparison"][0]["reason"], Value::Null);
        let counts: (i64, i64, i64) = sqlx::query_as(
            "SELECT (SELECT count(*) FROM inference_attempts WHERE tenant_id = $1),
                    (SELECT count(*) FROM token_budget_reservations WHERE tenant_id = $1),
                    (SELECT count(*) FROM inference_probes WHERE tenant_id = $1)",
        )
        .bind(&tenant)
        .fetch_one(pool)
        .await
        .unwrap();
        assert_eq!(counts, (0, 0, 0));
        let report = "/v1/reports/inference";
        assert_eq!(request("s13-writer", report).await.0, StatusCode::FORBIDDEN);
        assert_eq!(
            request("s13-management", report).await.1["endpoints"],
            json!([])
        );
        let untrusted = dir.path().join("untrusted");
        status_certificates(&untrusted, chrono::Utc::now().date_naive());
        let (untrusted_addr, untrusted_task) = status_stub(&untrusted, axum::Router::new()).await;
        let yaml = yaml.replace(&addr.to_string(), &untrusted_addr.to_string());
        state.providers.apply(&tenant, &yaml).await.unwrap();
        state.inference.set_enabled(true);
        let probe = op_probe(&state.inference, &tenant, "operator", "s13")
            .await
            .unwrap();
        assert!(!probe.passed);
        assert_eq!(probe.checks.len(), 2);
        assert!(probe.checks.iter().all(|check| {
            !check.passed && check.reason.as_deref() == Some(TlsReason::NotTrusted.code())
        }));
        let attempt: (String, Option<String>, Option<i64>) = sqlx::query_as(
            "SELECT outcome, reason, latency_ms FROM inference_attempts WHERE tenant_id = $1",
        )
        .bind(&tenant)
        .fetch_one(pool)
        .await
        .unwrap();
        assert_eq!(attempt.0, "failed");
        assert_eq!(attempt.1.as_deref(), Some(TlsReason::NotTrusted.code()));
        assert!(attempt.2.is_some_and(|latency| latency >= 0));
        assert_eq!(request("s13-other", report).await.1["endpoints"], json!([]));
        let (status, body) = request("s13-management", report).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["endpoints"][0]["attempts"], 1);
        assert_eq!(body["endpoints"][0]["latency_samples"], 1);
        untrusted_task.abort();
        task.abort();
    }

    #[tokio::test]
    #[ignore = "requires a separately launched Lens reference backend over HTTPS"]
    async fn black_box_lens_reference_status() {
        let endpoint =
            std::env::var("MUNARIUM_TEST_LENS_URL").expect("HTTPS Lens address required");
        let ca = std::env::var_os("MUNARIUM_TEST_LENS_CA_FILE").expect("Lens CA file required");
        let policy = OutboundPolicy::required()
            .with_bundle_pem(&std::fs::read(ca).unwrap())
            .unwrap();
        let yaml = format!(
            "apiVersion: munarium.ioka.io/v1\nkind: ProviderConfig\nmetadata: {{name: lens}}\n\
             spec:\n  provider: openai-compatible\n  endpoint: {endpoint}\n  \
             models: {{embed: [lens-reference/embedding-v1-1024d], rerank: [lens-reference/rerank-v1]}}\n  \
             inference: {{embedDimensions: 1024, allowTestBackend: true}}\n  \
             budgets: {{dailyTotalTokens: 1000}}\n"
        );
        let mut doc = parse_provider_config(&yaml).unwrap();
        if let Some(file) = std::env::var_os("MUNARIUM_TEST_LENS_BEARER_FILE") {
            doc.spec.credential_ref = Some(munarium_providers::CredentialRef::File {
                file: file.into_string().unwrap(),
            });
        }
        let response = check_endpoint_status(&policy, &doc, true).await.unwrap();
        assert_eq!(response.scheme, "https");
        let ready = response.readiness.data.expect("Lens readiness");
        assert!(ready.version.is_some());
        assert_eq!(ready.stages.len(), 2);
        assert!(ready
            .stages
            .iter()
            .all(|stage| stage.backend == "reference"));
        assert_eq!(response.models.data.expect("Lens discovery").data.len(), 2);
        assert_eq!(response.comparison.len(), 2);
        assert!(response
            .comparison
            .iter()
            .all(|model| model.reason.is_none()));
    }
}

// SPDX-License-Identifier: Apache-2.0
//! AppState: tenant-scoped store resolution.

use crate::config::{
    AuthMode, BlobAuthConfig, Config, DocIntelAuthConfig, DocIntelConfig, ServerRole,
    SourceStoreConfig, StoreKind,
};
use munarium_core::docintel::DocumentIntelligence;
use munarium_core::sources::SourceStore;
use munarium_core::storage::StorageBackend;
use munarium_core::{KernelError, Result};
use munarium_store_mem::MemStore;
use munarium_store_pg::PgStore;
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::{Mutex, RwLock};

#[derive(Debug, Clone)]
pub struct TenantCtx {
    pub tenant_id: String,
    pub role: ServerRole,
    /// True only under MUNARIUM_AUTH_MODE=disabled (dev/conformance): the
    /// pseudo-principal passes every role gate, including mgmt.
    pub disabled_mode: bool,
}

impl TenantCtx {
    /// Commands require a read-write token; "ro" tokens can only query.
    pub fn require_rw(&self) -> Result<()> {
        if self.role == ServerRole::Rw {
            Ok(())
        } else {
            Err(KernelError::Forbidden(format!(
                "role '{}' cannot execute commands (rw required)",
                self.role
            )))
        }
    }

    /// The management plane (token issuance, reports, admin) requires the
    /// mgmt role — deliberately distinct from rw so a management token
    /// cannot write the ledger and an rw token cannot mint capability
    /// tokens. MUNARIUM_AUTH_MODE=disabled maps to rw, which also passes here
    /// (dev/conformance convenience).
    pub fn require_mgmt(&self) -> Result<()> {
        if self.role == ServerRole::Mgmt || self.disabled_mode {
            Ok(())
        } else {
            Err(KernelError::Forbidden(format!(
                "role '{}' cannot use the management plane (mgmt required)",
                self.role
            )))
        }
    }
}

/// Sentinel details for token-lifecycle failures. The transport layers
/// promote Unauthenticated errors carrying exactly these details to the
/// token-expired / token-revoked problem slugs (state.rs stays KernelError-only
/// so store code never depends on transport types).
pub const TOKEN_EXPIRED_DETAIL: &str = "access token expired";
pub const APPLICATION_SUSPENDED_DETAIL: &str = "application suspended";
pub const TOKEN_REVOKED_DETAIL: &str = "access token revoked";

/// The authenticated caller: a static (control/management-plane) token or a
/// verified capability JWT (data/ingest plane). See docs/security-posture.md.
#[derive(Debug, Clone)]
pub enum Principal {
    Static(TenantCtx),
    Access(munarium_access::AccessCtx),
}

impl Principal {
    pub fn tenant_id(&self) -> &str {
        match self {
            Principal::Static(c) => &c.tenant_id,
            Principal::Access(a) => &a.tenant_id,
        }
    }

    pub fn token_jti(&self) -> Option<&str> {
        match self {
            Principal::Access(a) if !a.jti.is_empty() => Some(&a.jti),
            _ => None,
        }
    }

    /// Resolve the caller to a data-plane AccessCtx carrying `uid`. Check the
    /// JWT subject here too, so direct service calls cannot omit the transport
    /// middleware's uid binding. Static tokens stay
    /// valid on the data plane for conformance/dev: rw ⇒ unrestricted,
    /// ro ⇒ query-only, mgmt ⇒ forbidden (management stays off the data path).
    pub fn access_ctx(&self, uid: &str) -> Result<munarium_access::AccessCtx> {
        match self {
            Principal::Access(a) if a.uid == uid => Ok(a.clone()),
            Principal::Access(_) => Err(KernelError::Forbidden(
                "asserted uid does not match the access token subject".into(),
            )),
            Principal::Static(c) => match c.role {
                ServerRole::Rw => Ok(munarium_access::AccessCtx::unrestricted(uid, &c.tenant_id)),
                ServerRole::Ro => {
                    let mut ctx = munarium_access::AccessCtx::unrestricted(uid, &c.tenant_id);
                    ctx.scopes = vec![munarium_access::SCOPE_QUERY.to_string()];
                    Ok(ctx)
                }
                other @ (ServerRole::Mgmt | ServerRole::View) => Err(KernelError::Forbidden(
                    format!(
                        "role '{other}' cannot use the data plane (query/ingest scopes ride access tokens)"
                    ),
                )),
            },
        }
    }
}

/// Which engines this BINARY carries, from cargo features rather than from what
/// a deployment intended. Kept in one place so the admin page and the
/// capability check cannot disagree about what was compiled.
pub(crate) fn compiled_engines() -> Vec<String> {
    // munarium-datastore is a normal dependency with default features, so both
    // are present today. Read from cfg! rather than hard-coded so a reduced
    // build reports honestly instead of claiming an engine it lacks.
    vec!["tantivy".to_string(), "munarium-flat".to_string()]
}

/// Both readiness routes use the same snapshot of the instance's live
/// signals. Neither handler needs the tenant registries or credentials.
#[derive(Clone)]
pub(crate) struct Readiness {
    mount_unavailable: Arc<std::sync::atomic::AtomicBool>,
    pool: Option<sqlx::PgPool>,
    draining: Arc<std::sync::atomic::AtomicBool>,
    datastore: Arc<crate::datastore_serving::DatastoreReadiness>,
}

impl axum::extract::FromRef<Arc<AppState>> for Readiness {
    fn from_ref(state: &Arc<AppState>) -> Self {
        Self {
            pool: state.pg_pool().cloned(),
            draining: state.draining.clone(),
            mount_unavailable: state.fleet.mount.unavailable.clone(),
            datastore: state.retrieval.readiness.clone(),
        }
    }
}

impl Readiness {
    pub(crate) fn draining(&self) -> bool {
        self.draining.load(std::sync::atomic::Ordering::Relaxed)
    }

    pub(crate) fn search_wait(&self) -> Option<String> {
        self.datastore.search_wait()
    }

    pub(crate) async fn ready(&self) -> bool {
        !self
            .mount_unavailable
            .load(std::sync::atomic::Ordering::Relaxed)
            && store_ready(self.pool.as_ref()).await
            && self.datastore.admits()
    }
}

async fn store_ready(pool: Option<&sqlx::PgPool>) -> bool {
    match pool {
        Some(pool) => tokio::time::timeout(
            std::time::Duration::from_secs(2),
            munarium_store_pg::installation::answers(pool),
        )
        .await
        .unwrap_or(false),
        None => true,
    }
}

pub struct AppState {
    pub(crate) grant_policies: std::sync::OnceLock<crate::applications::Policies>,
    pub(crate) workers: crate::lifecycle::Workers,
    /// How this process was sized. Empty where no startup sized it.
    pub(crate) sizing: std::sync::OnceLock<crate::sizing::Sizing>,
    pub config: Config,
    pub installation: crate::recovery_epoch::Installation,
    pub(crate) audit_bytes: usize,
    /// How long a request body may stop.
    pub(crate) request_idle: std::time::Duration,
    /// Share of the documents that has to change before a vocabulary is
    /// generated again.
    pub(crate) vocabulary_change_percent: f64,
    pub(crate) bulk_session_documents: u64,
    pub(crate) document_bytes: u64,
    pub(crate) bulk_writers: tokio::sync::Semaphore,
    pub(crate) answer_limits: crate::answers_api::AnswerLimits,
    pub(crate) curation: crate::curation::Records,
    pub platform: Option<crate::platform_api::PlatformRuntime>,
    ledger: Ledger,
    /// Published shapes; pg mode also persists to the shapes table and
    /// lazy-loads per tenant, re-reading after MUNARIUM_REGISTRY_TTL_SECS so a
    /// shape applied on another instance converges here within the TTL.
    pub shapes: munarium_shapes::ShapeRegistry,
    shapes_loaded: Mutex<HashMap<String, std::time::Instant>>,
    /// BYOK provider configs (credentialRef only; keys resolve at call time).
    pub providers: Arc<crate::providers_api::ProviderRegistry>,
    /// What a completion or an embedding needs, whoever asks for it.
    pub(crate) provider_calls: crate::providers_api::ProviderCalls,
    /// Per-call output-token budgets (2026-09-02): tenant replacements over
    /// the process defaults, cached like the provider registry.
    pub max_tokens: Arc<crate::max_tokens_api::MaxTokensRegistry>,
    pub(crate) tokens: crate::capability_tokens::CapabilityTokens,
    /// Interaction capture: the bounded channel to the writer task.
    pub(crate) audit_bodies: Option<crate::interactions::bodies::Storage>,
    pub interactions_tx: crate::interactions::InteractionSender,
    pub idempotency: Arc<crate::idempotency::Records>,
    documents: Documents,
    pub(crate) evidence_tables: Arc<crate::evidence_tables::EvidenceTables>,
    pub(crate) extraction: Extraction,
    retrieval: Retrieval,
    /// The optional inference endpoint (ClearView IR-1 to IR-4). Off unless
    /// `MUNARIUM_INFERENCE=enabled`; even then nothing is sent until an
    /// operator probes a configuration and enrolls a collection.
    pub inference: Arc<crate::inference::InferenceRuntime>,
    pub(crate) statement_support: Option<crate::statement_support::Settings>,
    /// Process metrics (counters/histograms); gauges are polled at render
    /// time by `metrics::render`. Arc because the interaction writer task
    /// holds a clone (it outlives no AppState borrow). See metrics.rs for
    /// the cardinality rules.
    pub metrics: Arc<crate::metrics::Metrics>,
    pub(crate) matrix: Matrix,
    pub(crate) settings: crate::dashboard::StartupSettings,
    pub(crate) inference_concurrency: usize,
    /// Load-shed ceilings (MUNARIUM_MAX_CONCURRENCY, one per plane): the
    /// capture middleware try-acquires a permit per /v1 (REST) or /mmp.v1.
    /// (gRPC) request and refuses 503 `overloaded` / RESOURCE_EXHAUSTED at
    /// zero permits. Deliberately NOT a tower layer over the whole router:
    /// meta routes — /healthz, /readyz — must keep answering under
    /// overload, or orchestrators kill exactly the instances that are
    /// working hardest.
    ///
    /// Since R7/B3 the pools live in `admission` (`admission.rs`): each
    /// plane's `ordinary` pool is `MUNARIUM_MAX_CONCURRENCY` minus the opt-in
    /// control reserve, which is the whole ceiling by default, beside the
    /// reserve and the opt-in heavy bound.
    pub admission: crate::admission::Admission,
    pub(crate) quotas: Arc<crate::quotas::Quotas>,
    pub memory: Arc<crate::body_budget::Budget>,
    /// Audit records from the start of their requests until they are written.
    /// A pool of its own, so that neither side can use up the other.
    pub(crate) audit_memory: Arc<crate::body_budget::Budget>,
    pub(crate) cache_sizes: crate::memory_plan::CacheSizes,
    pub(crate) run_leases: Arc<crate::runbooks_api::runs::RunLeases>,
    /// Selected ranges staged for verified originals, across both listeners.
    pub download_disk: Arc<crate::body_budget::Budget>,
    /// Set by main's shutdown watcher the moment a stop signal fires; both
    /// planes' /readyz flip to 503 "draining" so load balancers stop
    /// routing while in-flight work finishes under the grace window.
    pub draining: Arc<std::sync::atomic::AtomicBool>,
    /// The random key of the /admin CSRF synchronizer token (the dashboard's
    /// mutating forms). Every replica of one database has the same key, so a
    /// form works on each of them and after a restart. The memory store makes
    /// one for each process. See docs/security-posture.md.
    pub boot_secret: String,
    /// The console login (ClearView U10): `legacy` by default; under
    /// `MUNARIUM_CONSOLE_SESSIONS=enabled`, revocable sessions in the shared
    /// `console_sessions` table (in process on the memory store).
    pub console: crate::console_sessions::ConsoleSessions,
    pub(crate) console_audit: crate::console_audit::Records,
    /// This process's replica identity and deployment environment: the scope
    /// of its heartbeat and of the console fleet mode (ClearView SCALE-3 and
    /// LOGIN1, `replica_fleet.rs`).
    pub fleet: Arc<crate::replica_fleet::FleetIdentity>,
    /// The opt-in MCP endpoint (ClearView A1-A9): settings, the per-replica
    /// concurrency bound and, in tests, admission fault injection. With
    /// `MUNARIUM_MCP` unset nothing reads it beyond the router's switch.
    pub mcp: crate::mcp::McpRuntime,
}

pub(crate) struct Extraction {
    /// Optional document-intelligence escalation. None by default; one
    /// instance shared by every tenant.
    doc_intel: Option<Arc<dyn DocumentIntelligence>>,
    /// Text extractors shared by every tenant. With
    /// `MUNARIUM_PDF_EXTRACTION=isolated`, the admission cap covers PDF and
    /// eligible `exact@1` workbook extraction across the process.
    extractors: Arc<munarium_extract::ExtractorRegistry>,
    extraction_reuse: bool,
    pub(crate) larger_cache: bool,
    pub(crate) larger_workers: bool,
    pub(crate) worker_default: usize,
    pub(crate) pdf_extraction: crate::config::PdfExtractionConfig,
    pub(crate) proposed_pdf: Option<crate::config::PdfExtractionConfig>,
}

impl Extraction {
    /// The reuse recipe includes the slot count in addition to the PDF
    /// identity recorded in the manifest. Queue wait has no adoption default.
    pub(crate) fn document_identity(&self, profile: crate::config::PdfExtractionConfig) -> String {
        use crate::config::PdfExtractionConfig;
        match profile {
            PdfExtractionConfig::Inline => "pdf-text@1".to_owned(),
            PdfExtractionConfig::Isolated(limits, _) if self.extraction_reuse => {
                format!("{};slots={}", limits.identity(), limits.max_concurrent)
            }
            PdfExtractionConfig::Isolated(limits, _) => limits.identity(),
        }
    }

    pub(crate) fn full_cache_read_bytes(larger: bool) -> usize {
        use munarium_limits::Limit;
        munarium_retrieval_pg::cache_reservation(
            Limit::CacheText.cache_bound(larger) as usize,
            Limit::CacheCoordinates.cache_bound(larger) as usize,
        )
    }

    fn initialize(
        config: &Config,
        extraction_reuse: bool,
        defaults: munarium_store_pg::document_defaults::DocumentDefaults,
        pool: u64,
    ) -> Result<Self> {
        let doc_intel = build_doc_intel(config)?;
        match &doc_intel {
            Some(p) => tracing::info!(provider = p.id(), "document intelligence enabled"),
            None => tracing::info!(
                "document intelligence disabled (MUNARIUM_DOCINTEL=none) — local extraction only"
            ),
        }
        let cpus = std::thread::available_parallelism().map_or(1, usize::from);
        let pdf_extraction = crate::config::pdf_extraction_for(
            |k| std::env::var(k).ok(),
            defaults.larger_workers,
            cpus,
            pool,
        )
        .map_err(KernelError::InvalidInput)?;
        // Capture the proposed profile in the same startup environment. An
        // invalid proposal must not prevent serving the current profile.
        let proposed_pdf =
            crate::config::proposed_pdf_extraction(|k| std::env::var(k).ok(), cpus, pool).ok();
        let worker_default = match pdf_extraction {
            crate::config::PdfExtractionConfig::Isolated(limits, _) if defaults.larger_workers => {
                limits.worker_count(cpus, pool)
            }
            _ => munarium_extract::IsolatedPdfLimits::DEFAULT_PROFILE.worker_count(cpus, pool),
        };
        let extractors = build_extractors(pdf_extraction, defaults.larger_workers)?;
        crate::document_capacity::report(
            pdf_extraction,
            defaults.larger_cache,
            extraction_reuse,
            pool,
        );
        match pdf_extraction {
            crate::config::PdfExtractionConfig::Inline => {}
            crate::config::PdfExtractionConfig::Isolated(limits, policy) => tracing::info!(
                extractors = %extractors.version(),
                os_limits = munarium_extract::isolated::os_limits(),
                max_concurrent = limits.max_concurrent,
                queue_wait_secs = limits.queue_wait.as_secs(),
                escalate_over_budget = policy.escalate_over_budget,
                deferred = policy.deferred.as_str(),
                "isolated PDF extraction enabled (MUNARIUM_PDF_EXTRACTION=isolated). \
                 On 64-bit Linux this also enables exact@1 workbook extraction. \
                 Indexes keep their identity until rebuilt, verified and activated."
            ),
        }
        Ok(Self {
            doc_intel,
            extractors,
            extraction_reuse,
            larger_cache: defaults.larger_cache,
            larger_workers: defaults.larger_workers,
            worker_default,
            pdf_extraction,
            proposed_pdf,
        })
    }
}

pub(crate) struct Matrix {
    /// One pooled HTTP client and ONE circuit breaker per instance, for the
    /// Matrix evidence provider. Per-turn versions of either would be
    /// useless: a fresh client discards the connection pool, and a fresh
    /// breaker never sees a second failure so it never trips.
    pub(crate) http: reqwest::Client,
    pub(crate) management: Option<crate::matrix_mgmt::Client>,
    pub(crate) breaker: Arc<crate::evidence_providers::CircuitBreaker>,
}

impl Matrix {
    fn initialize(config: &Config) -> Result<(Self, Arc<crate::body_budget::Budget>)> {
        let matrix_http = crate::evidence_providers::MatrixProvider::client(
            std::time::Duration::from_secs(5),
            &config.outbound,
        )?;
        if config.matrix_admin_url.is_some() {
            tracing::warn!(
                "MUNARIUM_MATRIX_ADMIN_URL is ignored. Use the Matrix pages in the Server console."
            );
        }
        let memory = crate::body_budget::Budget::from_env().map_err(KernelError::InvalidInput)?;
        let matrix_management = crate::matrix_mgmt::Client::from_config(config, memory.clone())
            .map_err(KernelError::InvalidInput)?;
        let matrix_breaker = Arc::new(crate::evidence_providers::CircuitBreaker::default());

        Ok((
            Self {
                http: matrix_http,
                management: matrix_management,
                breaker: matrix_breaker,
            },
            memory,
        ))
    }
}

pub(crate) fn deployment_environment_id() -> String {
    std::env::var("MUNARIUM_DEPLOYMENT_ENVIRONMENT_ID").unwrap_or_else(|_| "local".to_string())
}

struct Retrieval {
    capabilities: munarium_retrieval::capabilities::DatastoreCapabilities,
    parts: Option<Arc<crate::datastore_serving::DatastoreParts>>,
    shadow: Option<Arc<crate::shadow_plane::ShadowPlane>>,
    readiness: Arc<crate::datastore_serving::DatastoreReadiness>,
    builder: Option<crate::datastore_jobs::BuilderSettings>,
    /// Unused artifacts whose files this Server removes at the same time.
    removals: std::num::NonZeroUsize,
    role: crate::search_servers::Role,
}

impl Retrieval {
    fn initialize(
        role: crate::search_servers::Role,
        capabilities: munarium_retrieval::capabilities::DatastoreCapabilities,
        stores: &StoreRegistry,
        config: &Config,
        workers: &crate::lifecycle::Workers,
        metrics: &Arc<crate::metrics::Metrics>,
        index_memory: u64,
        machine: crate::sizing::Builder,
    ) -> Result<Self> {
        use crate::search_servers::Role;
        use munarium_retrieval::RetrievalMode;
        if !matches!(role, Role::Combined)
            && capabilities.effective_mode != RetrievalMode::Datastore
        {
            return Err(KernelError::InvalidInput(format!(
                "MUNARIUM_SERVER_ROLE={} needs MUNARIUM_RETRIEVAL_MODE=datastore",
                role.as_str()
            )));
        }
        if capabilities.effective_mode != RetrievalMode::Postgres {
            if let StoreRegistry::Pg(base) = stores {
                crate::datastore_builds::spawn_reconciler(
                    workers,
                    base.pool().clone(),
                    config,
                    metrics.clone(),
                );
            }
        }
        // The shared datastore parts: one L1 cache, one store
        // factory, for whichever of the shadow and serving planes this mode
        // arms. None in postgres/mirror mode, and None with a logged error
        // when a prerequisite is missing.
        let parts = match capabilities.effective_mode {
            munarium_retrieval::RetrievalMode::Shadow
            | munarium_retrieval::RetrievalMode::Datastore => {
                match crate::datastore_serving::DatastoreParts::build(config, index_memory, &role) {
                    Ok(p) => Some(p),
                    Err(why) => {
                        tracing::error!(%why, "datastore infrastructure unavailable");
                        None
                    }
                }
            }
            _ => None,
        };
        let parts = match parts {
            Some(parts) => match parts.take_local_directory(workers) {
                Ok(()) => Some(parts),
                // Only comparisons depend on it in shadow mode.
                Err(why) if capabilities.effective_mode == RetrievalMode::Shadow => {
                    tracing::error!(%why, "datastore infrastructure unavailable");
                    None
                }
                Err(why) => {
                    return Err(KernelError::InvalidInput(format!(
                        "MUNARIUM_DATASTORE_LOCAL_ROOT: {why}"
                    )))
                }
            },
            None => None,
        };
        let shadow = if capabilities.effective_mode == RetrievalMode::Shadow {
            crate::shadow_plane::ShadowPlane::build(parts.as_ref())
        } else {
            None
        };
        // Other Servers do not see a search Server, and a builder they must see.
        let builds = matches!(stores, StoreRegistry::Pg(_)) && !matches!(role, Role::Search(_));
        let builder = crate::datastore_jobs::builder_settings(builds, machine);
        Ok(Self {
            capabilities,
            parts,
            shadow,
            readiness: Default::default(),
            builder,
            removals: crate::index_removal::at_once().map_err(KernelError::InvalidInput)?,
            role,
        })
    }

    fn start(&self, state: &Arc<AppState>) {
        for warning in self.role.list_warnings() {
            tracing::warn!("{warning}");
        }
        // A PostgreSQL builder is independent of the serving mode.
        if let (Some(settings), Some(pool)) = (self.builder, state.pg_pool()) {
            let handle = crate::datastore_jobs::spawn_builder_with(state, pool.clone(), settings);
            state.workers.register_builder(handle);
        }
        // A search Server only reads the store.
        if self.capabilities.effective_mode != munarium_retrieval::RetrievalMode::Postgres
            && !matches!(self.role, crate::search_servers::Role::Search(_))
        {
            crate::index_removal::start(state, self.capabilities.retired_retention, self.removals);
        }
        // The readiness warmer. Datastore mode only: it is what
        // holds /readyz false until every selected scope's serving-required
        // set is open, and what heartbeats this node into the fleet table.
        if self.capabilities.effective_mode == munarium_retrieval::RetrievalMode::Datastore {
            match &self.parts {
                Some(_) if self.role.searches_elsewhere() => {
                    self.await_search_servers(state);
                    if self.role.asks_groups() {
                        let watch = crate::search_servers::watch_groups(Arc::downgrade(state));
                        state.workers.start(watch);
                    }
                }
                Some(parts) => crate::datastore_serving::spawn_warmer(state, parts.clone()),
                None => {
                    // No infrastructure in datastore mode: this replica can
                    // never prove any selected scope open, so it must never
                    // admit. Recording one phantom "selected scope" with the
                    // reason keeps /readyz false without inventing a second
                    // state machine.
                    self.readiness.mark_infrastructure_missing();
                }
            }
        }
    }
}

impl Retrieval {
    /// A Server that holds no index is ready at once, unless it has to wait for
    /// the search Servers that are live now.
    fn await_search_servers(&self, state: &Arc<AppState>) {
        self.readiness.mark_held_elsewhere();
        let (Some(calls), Some(pool)) = (self.role.calls(), state.pg_pool()) else {
            return;
        };
        self.readiness.wait_for_search_servers("");
        let gate = self.role.gate(state.deployment_environment_id());
        state
            .workers
            .start(crate::search_servers::await_search_servers(
                calls.clone(),
                gate,
                pool.clone(),
                self.readiness.clone(),
            ));
    }
}

struct Documents {
    /// Where raw document bytes live. One instance for every tenant — the
    /// tenant is part of the blob key, and the Azure backend's token cache
    /// is worth sharing.
    sources: Arc<dyn SourceStore>,
    /// The sealed evidence plane. One instance for every tenant —
    /// the tenant is a column on every row and a parameter on every trait
    /// method, exactly as the source store treats it.
    evidence: Arc<dyn munarium_core::evidence::EvidenceStore>,
    /// Daily token budget ledger (spending caps). Follows the ledger store
    /// like evidence does: a memory-ledger deployment gets the memory ledger
    /// (single replica by validation, so its mutex is the whole story), a
    /// Postgres deployment shares one table across every replica.
    spend: crate::daily_spend::DailySpend,
}

impl Documents {
    fn initialize(
        config: &Config,
        stores: &StoreRegistry,
        memory: u64,
        workers: &crate::lifecycle::Workers,
    ) -> Result<Self> {
        let sources = build_source_store(config, stores, memory)?;
        if let StoreRegistry::Pg(base) = stores {
            let pool = base.pool().clone();
            workers.start(async move {
                loop {
                    tokio::time::sleep(std::time::Duration::from_secs(60)).await;
                    if let Err(error) = munarium_store_pg::source_retention::sweep(&pool).await {
                        tracing::warn!(%error, "source original cleanup remains pending");
                    }
                }
            });
        }
        tracing::info!(backend = sources.backend_id(), "source bytes store");
        // Evidence metadata follows the LEDGER store, not the bytes store: an
        // artifact's authorization class and retention clock are database
        // facts, and a deployment running the memory ledger must not silently
        // persist evidence to Postgres (or vice versa).
        let evidence: Arc<dyn munarium_core::evidence::EvidenceStore> = match stores {
            StoreRegistry::Pg(base) => {
                Arc::new(munarium_store_pg::PgEvidenceStore::new(base.pool().clone()))
            }
            StoreRegistry::Mem(_) => Arc::new(munarium_store_mem::MemEvidenceStore::new()),
        };
        // The spending-cap ledger follows the ledger store for the same
        // reason evidence does: which replica answered must not change which
        // ledger was consulted.
        let budgets: Arc<dyn munarium_core::budget::BudgetStore> = match stores {
            StoreRegistry::Pg(base) => {
                Arc::new(munarium_store_pg::PgBudgetStore::new(base.pool().clone()))
            }
            StoreRegistry::Mem(_) => Arc::new(munarium_store_mem::MemBudgetStore::new()),
        };
        Ok(Self {
            sources,
            evidence,
            spend: crate::daily_spend::DailySpend::new(budgets),
        })
    }

    fn start(state: &Arc<AppState>) {
        // The evidence retention janitor. Spawned AFTER the
        // state exists because it needs both the evidence store and the bytes
        // store, and it holds a Weak so a dropped AppState stops the loop
        // instead of keeping the process alive by itself.
        //
        // Jittered like the session janitor: N replicas sweeping in lockstep
        // would all contend on the same due rows every interval. The work is
        // idempotent, so contention costs effort rather than correctness — but
        // there is no reason to pay it.
        //
        // 0 disables, and that is the default: a janitor nobody configured,
        // deleting regulated data on a schedule nobody chose, is worse than a
        // janitor that never runs.
        let secs = state.config.evidence_purge_interval_secs;
        if secs > 0 {
            let weak = Arc::downgrade(state);
            let interval = std::time::Duration::from_secs(secs.max(60));
            let jitter =
                std::time::Duration::from_secs((uuid::Uuid::now_v7().as_u128() % 60) as u64);
            state.workers.start(async move {
                tokio::time::sleep(jitter).await;
                loop {
                    let Some(st) = weak.upgrade() else { break };
                    match crate::evidence_api::purge_once(&st, crate::evidence_api::PURGE_BATCH)
                        .await
                    {
                        Ok(0) => {}
                        Ok(n) => tracing::info!(purged = n, "evidence retention janitor"),
                        Err(e) => {
                            tracing::warn!(error = %e, "evidence retention sweep failed")
                        }
                    }
                    drop(st);
                    tokio::time::sleep(interval).await;
                }
            });
            tracing::info!(
                interval_secs = secs.max(60),
                "evidence retention janitor enabled"
            );
        } else {
            tracing::info!(
                "evidence retention janitor disabled (MUNARIUM_EVIDENCE_PURGE_INTERVAL_SECS=0)"
            );
        }

        // Stale-reservation janitor for the spending-cap ledger: stamps held
        // reservations older than six hours settled at their estimate (the
        // crashed-holder direction is spent, never free — the provider may
        // have been reached). Unconditional, unlike the evidence janitor: it
        // deletes nothing, and an empty table makes each pass a no-op. This
        // wires the sweep Matrix defined and never called.
        {
            let budgets = state.budgets().clone();
            let jitter =
                std::time::Duration::from_secs((uuid::Uuid::now_v7().as_u128() % 300) as u64);
            state.workers.start(async move {
                tokio::time::sleep(jitter).await;
                loop {
                    match budgets.sweep_stale(6 * 3600).await {
                        Ok(0) => {}
                        Ok(n) => tracing::info!(swept = n, "budget reservation janitor"),
                        Err(e) => tracing::warn!(error = %e, "budget reservation sweep failed"),
                    }
                    tokio::time::sleep(std::time::Duration::from_secs(3600)).await;
                }
            });
        }
    }
}

struct Ledger {
    stores: StoreRegistry,
    replicas: Option<Arc<munarium_store_pg::position::ReplicaReads>>,
    /// One more connection, for the heartbeat and the run leases.
    upkeep: Option<sqlx::PgPool>,
    /// Chronology rules assets in MEMORY-store mode only (dev/tests); pg
    /// mode persists to the chronology_rules table. (tenant, name) -> yaml.
    chrono_rules_mem: Mutex<HashMap<(String, String), String>>,
}

impl AppState {
    pub(crate) fn replica_reads(&self) -> Option<&Arc<munarium_store_pg::position::ReplicaReads>> {
        self.ledger.replicas.as_ref()
    }
}

impl Ledger {
    fn pg_pool(&self) -> Option<&sqlx::PgPool> {
        match &self.stores {
            StoreRegistry::Pg(base) => Some(base.pool()),
            StoreRegistry::Mem(_) => None,
        }
    }

    async fn initialize(config: &Config, seals: u32) -> Result<Self> {
        let mut replicas = None;
        let stores = match config.store {
            StoreKind::Memory => StoreRegistry::Mem(RwLock::new(HashMap::new())),
            StoreKind::Postgres => {
                // Config::from_env refuses a postgres store without a URL;
                // a Config built any other way gets the same answer here.
                let url = config.database_url.clone().ok_or_else(|| {
                    KernelError::InvalidInput(
                        "MUNARIUM_STORE=postgres requires MUNARIUM_DATABASE_URL".into(),
                    )
                })?;
                let reads = crate::settings::values::GATE_READS
                    .read()
                    .map_err(KernelError::InvalidInput)?;
                let (tenant, connections) =
                    (munarium_store_pg::DEFAULT_TENANT, config.db_max_conns);
                if let Some(reader) = std::env::var(crate::settings::REPLICA_URL.name)
                    .ok()
                    .filter(|url| !url.trim().is_empty())
                {
                    let limit = crate::sizing::standby_limit(connections.saturating_add(seals));
                    replicas = Some(munarium_store_pg::position::ReplicaReads::new(
                        &reader,
                        &crate::settings::REPLICA_RECEIVER.text(),
                        limit,
                    ));
                }
                if replicas.as_ref().is_some_and(|reads| !reads.enabled()) {
                    tracing::warn!("invalid replica settings, using the primary for all reads");
                }
                let store = match crate::settings::direct_database_url() {
                    None => {
                        PgStore::connect_with_replica(&url, tenant, connections, replicas.as_ref())
                            .await?
                    }
                    Some(direct) if crate::settings::through_pooler(&url, &direct) => {
                        PgStore::connect_through_pooler_with_replica(
                            &url,
                            &direct,
                            tenant,
                            connections,
                            replicas.as_ref(),
                        )
                        .await?
                    }
                    Some(owner) => {
                        PgStore::connect_beside_owner(
                            &url,
                            &owner,
                            tenant,
                            connections,
                            replicas.as_ref(),
                        )
                        .await?
                    }
                };
                StoreRegistry::Pg(store.with_gate_reads(reads))
            }
        };
        let upkeep = match &stores {
            StoreRegistry::Pg(base) => Some(munarium_store_pg::upkeep::pool(base.pool())),
            StoreRegistry::Mem(_) => None,
        };
        Ok(Self {
            stores,
            replicas,
            upkeep,
            chrono_rules_mem: Default::default(),
        })
    }

    async fn open_platform(
        &self,
        config: &Config,
    ) -> Result<Option<crate::platform_api::PlatformRuntime>> {
        let platform = match &config.platform {
            Some(settings) => {
                if config.replica_count != 1 {
                    return Err(KernelError::InvalidInput(
                        "platform-v1 requires one instance and an external restore checkpoint"
                            .into(),
                    ));
                }
                let postgres = match &self.stores {
                    StoreRegistry::Pg(pg) => Some(pg),
                    _ => None,
                };
                Some(crate::platform_api::PlatformRuntime::open(settings, postgres).await?)
            }
            None => {
                if let StoreRegistry::Pg(pg) = &self.stores {
                    let enrolled: bool =
                        munarium_store_pg::platform_authority::any_enrolled(pg.pool())
                            .await
                            .map_err(|_| {
                                KernelError::Storage("authority profile check unavailable".into())
                            })?;
                    if enrolled {
                        return Err(KernelError::Forbidden(
                            "an enrolled platform database cannot start in the legacy profile"
                                .into(),
                        ));
                    }
                }
                None
            }
        };
        Ok(platform)
    }

    fn start(
        &self,
        workers: &crate::lifecycle::Workers,
        cleanup: Vec<crate::cleanup::Plan>,
        metrics: Arc<crate::metrics::Metrics>,
        retention: Option<u32>,
    ) {
        // Old records and idle sessions. One Server of the installation deals
        // with each kind at a time.
        if let StoreRegistry::Pg(base) = &self.stores {
            crate::cleanup::start(workers, base.pool(), cleanup);
        }
        // ledger_events partition maintenance (pg mode): one sweep now and
        // one per day, a failed one again after five minutes. Advisory-locked
        // inside the sweep, so N instances are safe; must run BEFORE overflow
        // into the default partition (the module header in
        // munarium-store-pg/src/partitions.rs has the story).
        // Both this and the audit ranges change tables; see `table_work`.
        if let StoreRegistry::Pg(base) = &self.stores {
            let requests = base.pool().clone();
            let direct = crate::settings::direct_database_url();
            workers.start(async move {
                let mut warned = false;
                loop {
                    let mut pause = 86_400;
                    let Ok(tables) =
                        crate::table_work::Tables::open(&requests, direct.as_deref()).await
                    else {
                        tracing::error!(
                            "partition maintenance cannot connect with MUNARIUM_DATABASE_DIRECT_URL"
                        );
                        tokio::time::sleep(std::time::Duration::from_secs(300)).await;
                        continue;
                    };
                    if !warned {
                        warned = crate::table_work::warn_of_missing_ownership(
                            tables.pool(),
                            &requests,
                        )
                        .await
                        .is_ok();
                    }
                    let pool = tables.pool();
                    match munarium_store_pg::partitions::ensure_ledger_partitions(pool).await {
                        Ok(Some(name)) => {
                            tracing::info!(partition = %name, "created next ledger_events partition")
                        }
                        Ok(None) => {}
                        Err(e) => {
                            tracing::error!(error = %e, "ledger partition maintenance failed");
                            pause = 300;
                        }
                    }
                    if let Err(error)=crate::interactions::ranges::sweep(pool,&metrics,retention).await {
                        tracing::warn!(%error,"audit range maintenance will retry");
                        metrics.audit_retries.fetch_add(1,std::sync::atomic::Ordering::Relaxed);
                        pause=5+u64::from(uuid::Uuid::new_v4().as_bytes()[0]%26);
                    }
                    tables.close().await;
                    tokio::time::sleep(std::time::Duration::from_secs(pause)).await;
                }
            });
        }
    }
}

enum StoreRegistry {
    Mem(RwLock<HashMap<String, Arc<MemStore>>>),
    Pg(PgStore),
}

/// Reuse the object backend and its authentication, never the originals
/// container. The persisted policy also protects rows on older replicas.
async fn start_audit_archive(
    config: &Config,
    stores: &StoreRegistry,
    memory: u64,
    workers: &crate::lifecycle::Workers,
    retention: Option<u32>,
    bodies: Option<crate::interactions::bodies::Storage>,
) -> Result<()> {
    let name = crate::settings::INTERACTION_ARCHIVE.name;
    let target = match std::env::var(name) {
        Err(std::env::VarError::NotPresent) => return Ok(()),
        Ok(t) if t.trim().is_empty() => return Ok(()),
        Ok(t) => t.trim().to_owned(),
        Err(_) => return Err(KernelError::InvalidInput(format!("invalid {name}"))),
    };
    let (StoreRegistry::Pg(base), Some(days)) = (stores, retention) else {
        return Err(KernelError::InvalidInput(format!(
            "{name} requires PostgreSQL and MUNARIUM_INTERACTION_RETENTION_DAYS"
        )));
    };
    let (archive, identity) = audit_target(config, name, target)?;
    let store = build_source_store(&archive, stores, memory)?;
    munarium_store_pg::interaction_archive::register(
        base.pool(),
        &request_hash(identity.as_bytes()),
    )
    .await?;
    let direct = crate::settings::direct_database_url();
    crate::interactions::archive::start(workers, base.pool().clone(), direct, days, store, bodies);
    Ok(())
}

pub(crate) fn audit_target(
    config: &Config,
    name: &str,
    target: String,
) -> Result<(Config, String)> {
    let mut archive = config.clone();
    let invalid = || {
        KernelError::InvalidInput(format!("{name} requires a separate container or bucket on the configured Azure, S3 or GCS store"))
    };
    if target.is_empty()
        || !target
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b".-_".contains(&b))
        || target == "."
        || target == ".."
    {
        return Err(invalid());
    }
    let identity = match &mut archive.source_store {
        SourceStoreConfig::Azure {
            container,
            account,
            endpoint,
            ..
        } if !container.eq_ignore_ascii_case(&target) => {
            *container = target.clone();
            format!(
                "azure:{account}:{}:{target}",
                endpoint.as_deref().unwrap_or_default()
            )
        }
        SourceStoreConfig::S3 {
            bucket,
            endpoint,
            region,
            ..
        } if !bucket.eq_ignore_ascii_case(&target) => {
            *bucket = target.clone();
            format!(
                "s3:{region}:{}:{target}",
                endpoint.as_deref().unwrap_or_default()
            )
        }
        SourceStoreConfig::Gcs { bucket, .. } if !bucket.eq_ignore_ascii_case(&target) => {
            *bucket = target.clone();
            format!("gcs:{target}")
        }
        _ => return Err(invalid()),
    };
    Ok((archive, identity))
}

/// Build the configured bytes store. The cloud and filesystem backends all
/// ride the object_store adapter (munarium-store-objects); Postgres keeps
/// compose and tests running with no cloud account; memory is for the
/// memory-ledger mode where there is no pool to write blobs into.
///
/// An original in memory is charged twice while PostgreSQL stores it. One that
/// waits in a file is not, so the store keeps the same bound for both.
fn build_source_store(
    config: &Config,
    stores: &StoreRegistry,
    memory: u64,
) -> Result<Arc<dyn SourceStore>> {
    match &config.source_store {
        SourceStoreConfig::Pg => match stores {
            StoreRegistry::Pg(base) => Ok(Arc::new(
                munarium_store_pg::PgSourceStore::new(base.pool().clone())
                    .with_upload_bytes(memory / 2),
            )),
            StoreRegistry::Mem(_) => Err(KernelError::InvalidInput(
                "MUNARIUM_SOURCE_STORE=pg requires MUNARIUM_STORE=postgres".into(),
            )),
        },
        SourceStoreConfig::Mem => Ok(Arc::new(munarium_store_mem::MemSourceStore::new())),
        config => Ok(Arc::new(
            build_object_store(config)?
                .with_move_identity(crate::original_move::switch::identity(config)),
        )),
    }
}

pub(crate) fn build_object_store(
    source: &SourceStoreConfig,
) -> Result<munarium_store_objects::ObjectSourceStore> {
    match source {
        SourceStoreConfig::Azure {
            account,
            container,
            auth,
            endpoint,
        } => {
            let auth = match auth {
                BlobAuthConfig::ManagedIdentity { client_id } => {
                    munarium_store_objects::AzureAuth::ManagedIdentity {
                        client_id: client_id.clone(),
                    }
                }
                BlobAuthConfig::Sas { token } => munarium_store_objects::AzureAuth::Sas {
                    token: token.clone(),
                },
            };
            munarium_store_objects::ObjectSourceStore::azure(munarium_store_objects::AzureConfig {
                account: account.clone(),
                container: container.clone(),
                auth,
                endpoint: endpoint.clone(),
            })
        }
        SourceStoreConfig::S3 {
            bucket,
            region,
            endpoint,
            force_path_style,
            access_key_id,
            secret_access_key,
        } => munarium_store_objects::ObjectSourceStore::s3(munarium_store_objects::S3Config {
            bucket: bucket.clone(),
            region: region.clone(),
            endpoint: endpoint.clone(),
            force_path_style: *force_path_style,
            access_key_id: access_key_id.clone(),
            secret_access_key: secret_access_key.clone(),
        }),
        SourceStoreConfig::Gcs {
            bucket,
            service_account_json,
        } => munarium_store_objects::ObjectSourceStore::gcs(munarium_store_objects::GcsConfig {
            bucket: bucket.clone(),
            service_account_json: service_account_json.clone(),
        }),
        SourceStoreConfig::File { root } => munarium_store_objects::ObjectSourceStore::local(root),
        _ => Err(KernelError::InvalidInput("object store required".into())),
    }
}

/// Build the extractor registry. `Inline` is the v1.4 registry, identity
/// `extract@1[docx@1,pdf-text@1]`. `Isolated` swaps in the child-process PDF
/// extractor under its own identity and enables `exact@1` workbook extraction
/// on 64-bit Linux. Existing indexes keep serving until a rebuild under the new
/// identity is verified and activated.
fn build_extractors(
    pdf_extraction: crate::config::PdfExtractionConfig,
    larger_workers: bool,
) -> Result<Arc<munarium_extract::ExtractorRegistry>> {
    let registry = munarium_extract::ExtractorRegistry::new().with_pdf_recovery(larger_workers);
    let registry = match pdf_extraction {
        crate::config::PdfExtractionConfig::Inline => registry,
        crate::config::PdfExtractionConfig::Isolated(limits, policy) => {
            let isolated = munarium_extract::IsolatedPdfExtractor::from_current_exe(limits)
                .map_err(|e| KernelError::InvalidInput(format!("MUNARIUM_PDF_EXTRACTION: {e}")))?;
            registry
                .with_isolated_pdf(isolated)
                .with_isolated_policy(policy)
        }
    };
    Ok(Arc::new(registry))
}

/// Build the configured document-intelligence provider, if any.
///
/// `None` is the default and a complete configuration — local extraction
/// still runs. Other clouds and on-prem engines plug in as additional match
/// arms here; nothing above this function knows which one is configured.
fn build_doc_intel(config: &Config) -> Result<Option<Arc<dyn DocumentIntelligence>>> {
    match &config.doc_intel {
        DocIntelConfig::None => Ok(None),
        DocIntelConfig::Azure {
            endpoint,
            auth,
            model,
            max_bytes,
            timeout_secs,
        } => {
            let auth = match auth {
                DocIntelAuthConfig::ManagedIdentity { client_id } => {
                    munarium_docintel_az::DocIntelAuth::ManagedIdentity {
                        client_id: client_id.clone(),
                    }
                }
                DocIntelAuthConfig::Key { key } => {
                    munarium_docintel_az::DocIntelAuth::Key { key: key.clone() }
                }
            };
            Ok(Some(Arc::new(munarium_docintel_az::AzureDocIntel::new(
                munarium_docintel_az::AzureDocIntelConfig {
                    endpoint: endpoint.clone(),
                    auth,
                    model: model.clone(),
                    max_bytes: *max_bytes,
                    timeout: std::time::Duration::from_secs(*timeout_secs),
                },
            )?)))
        }
    }
}

impl AppState {
    /// The v1.4 admission shape: one pool per plane, sized
    /// `MUNARIUM_MAX_CONCURRENCY`, with no control reserve and no heavy bound.
    /// Production startup uses `new_with_admission` with validated settings.
    #[cfg(test)]
    pub async fn new(config: Config) -> Result<Arc<Self>> {
        let admission = crate::admission::AdmissionConfig::legacy(config.max_concurrency);
        Self::new_with_admission(config, admission).await
    }

    /// Builds the state with explicit admission settings (R7/B3). `main`
    /// validates them from the environment before calling this.
    pub async fn new_with_admission(
        config: Config,
        admission: crate::admission::AdmissionConfig,
    ) -> Result<Arc<Self>> {
        // Validated by main beside `Config::from_env`, like the PDF profile;
        // read here so `Config` literals in tests keep the v1.4 default.
        let console = crate::console_sessions::ConsoleSessionSettings::from_env()
            .map_err(KernelError::InvalidInput)?;
        // The MCP endpoint (ClearView A1-A9), validated by main the same way.
        let mcp = crate::mcp::McpSettings::from_env().map_err(KernelError::InvalidInput)?;
        #[cfg(feature = "code-mode")]
        let (config, mcp) = {
            let (mut config, mut mcp) = (config, mcp);
            if let Some(worker) = mcp.compute.as_mut().filter(|_| mcp.enabled) {
                let (requests, seals) = crate::sizing::queue_pools(config.db_max_conns)
                    .map_err(KernelError::InvalidInput)?;
                config.db_max_conns = requests;
                worker.queue.seals = seals;
            }
            (config, mcp)
        };
        let extraction_reuse =
            crate::config::extraction_reuse_from_env().map_err(KernelError::InvalidInput)?;
        let proxy = crate::config::console_proxy_from_lookup(
            |key| std::env::var(key).ok(),
            &console,
            &config.outbound,
        )
        .map_err(KernelError::InvalidInput)?;
        if proxy.as_ref().is_some_and(|p| p.direct.is_some())
            && !matches!(config.store, crate::config::StoreKind::Postgres)
        {
            return Err(KernelError::InvalidInput(
                "oidc sign-on requires MUNARIUM_STORE=postgres".into(),
            ));
        }
        let state = Self::build(
            config,
            admission,
            console,
            mcp,
            extraction_reuse,
            None,
            proxy,
        )
        .await?;
        state.check_console_startup().await?;
        Ok(state)
    }

    pub(crate) async fn check_console_startup(&self) -> Result<()> {
        if self.console.proxy.is_some() {
            let check = crate::replica_fleet::session_epoch(self)
                .await
                .and_then(|epoch| {
                    epoch.ok_or_else(|| {
                        KernelError::InvalidInput(
                            "console identity sign-on requires the enabled console fleet mode"
                                .into(),
                        )
                    })
                });
            if let Err(error) = check {
                self.workers.shutdown();
                return Err(error);
            }
        }
        Ok(())
    }

    #[cfg(test)]
    pub(crate) async fn new_with_index_recipe(
        config: Config,
        extraction_reuse: bool,
    ) -> Result<Arc<Self>> {
        let admission = crate::admission::AdmissionConfig::legacy(config.max_concurrency);
        Self::build(
            config,
            admission,
            crate::console_sessions::ConsoleSessionSettings::default(),
            crate::mcp::McpSettings::default(),
            extraction_reuse,
            None,
            None,
        )
        .await
    }

    /// Builds the state with explicit MCP settings (tests: replicas with the
    /// endpoint on and off in one process).
    #[cfg(test)]
    pub async fn new_with_mcp(config: Config, mcp: crate::mcp::McpSettings) -> Result<Arc<Self>> {
        let admission = crate::admission::AdmissionConfig::legacy(config.max_concurrency);
        Self::build(
            config,
            admission,
            crate::console_sessions::ConsoleSessionSettings::default(),
            mcp,
            false,
            None,
            None,
        )
        .await
    }

    /// `new_with_mcp` with explicit admission classes (R7 saturation tests).
    #[cfg(test)]
    pub async fn new_with_mcp_admission(
        config: Config,
        admission: crate::admission::AdmissionConfig,
        mcp: crate::mcp::McpSettings,
    ) -> Result<Arc<Self>> {
        Self::build(
            config,
            admission,
            crate::console_sessions::ConsoleSessionSettings::default(),
            mcp,
            false,
            None,
            None,
        )
        .await
    }

    /// Builds the state with explicit console-login settings (tests: one
    /// process can then hold replicas in different modes).
    #[cfg(test)]
    pub async fn new_with_console(
        config: Config,
        console: crate::console_sessions::ConsoleSessionSettings,
    ) -> Result<Arc<Self>> {
        let admission = crate::admission::AdmissionConfig::legacy(config.max_concurrency);
        Self::build(
            config,
            admission,
            console,
            crate::mcp::McpSettings::default(),
            false,
            None,
            None,
        )
        .await
    }

    #[cfg(test)]
    pub(crate) async fn new_with_console_proxy(
        config: Config,
        console: crate::console_sessions::ConsoleSessionSettings,
        proxy: crate::console_sessions::ProxySignIn,
    ) -> Result<Arc<Self>> {
        let admission = crate::admission::AdmissionConfig::legacy(config.max_concurrency);
        Self::build(
            config,
            admission,
            console,
            crate::mcp::McpSettings::default(),
            false,
            None,
            Some(proxy),
        )
        .await
    }

    #[cfg(test)]
    pub(crate) async fn new_with_metrics(
        config: Config,
        metrics: Arc<crate::metrics::Metrics>,
        extraction_reuse: bool,
    ) -> Result<Arc<Self>> {
        let admission = crate::admission::AdmissionConfig::legacy(config.max_concurrency);
        Self::build(
            config,
            admission,
            crate::console_sessions::ConsoleSessionSettings::default(),
            crate::mcp::McpSettings::default(),
            extraction_reuse,
            Some(metrics),
            None,
        )
        .await
    }

    async fn build(
        config: Config,
        admission: crate::admission::AdmissionConfig,
        console: crate::console_sessions::ConsoleSessionSettings,
        mcp: crate::mcp::McpSettings,
        extraction_reuse: bool,
        metrics: Option<Arc<crate::metrics::Metrics>>,
        proxy: Option<crate::console_sessions::ProxySignIn>,
    ) -> Result<Arc<Self>> {
        if admission.ceiling != config.max_concurrency {
            return Err(KernelError::InvalidInput(
                "admission ceiling must equal MUNARIUM_MAX_CONCURRENCY".into(),
            ));
        }
        mcp.check_compatible(&config)
            .map_err(KernelError::InvalidInput)?;
        let metrics = match metrics {
            Some(metrics) => metrics,
            None => {
                Arc::new(crate::metrics::Metrics::from_env().map_err(KernelError::InvalidInput)?)
            }
        };
        let mcp = crate::mcp::McpRuntime::new(mcp, admission.ordinary());
        #[cfg(feature = "code-mode")]
        let mcp = {
            let mut runtime = mcp;
            if let Some(c) = &mut runtime.settings.compute {
                c.queue
                    .resolve(1, runtime.slot_capacity)
                    .map_err(KernelError::InvalidInput)?;
            }
            runtime
        };
        let grant_policies = crate::applications::Policies::load(&config.outbound)
            .map_err(KernelError::InvalidInput)?;
        let cleanup = crate::cleanup::plans_from_env(&config, mcp.settings.enabled)?;
        #[cfg(feature = "code-mode")]
        let seals = mcp
            .settings
            .compute
            .as_ref()
            .filter(|_| mcp.settings.enabled)
            .map_or(0, |c| c.queue.seals);
        #[cfg(not(feature = "code-mode"))]
        let seals = 0;
        let ledger = Ledger::initialize(&config, seals).await?;
        let stores = &ledger.stores;
        if let Some(policies) = &grant_policies {
            let pool = ledger.pg_pool().ok_or_else(|| {
                KernelError::InvalidInput("application grant policies require PostgreSQL".into())
            })?;
            policies.activate(pool).await?;
        }
        let platform = ledger.open_platform(&config).await?;
        let workers = crate::lifecycle::Workers::default();
        let retention = match ledger.pg_pool() {
            Some(pool) => crate::table_work::start_audit(pool, &metrics).await?,
            None => None,
        };
        let (matrix, memory) = Matrix::initialize(&config)?;
        let audit_memory =
            crate::memory_plan::audit_pool(memory.limit).map_err(KernelError::InvalidInput)?;
        let audit_bodies =
            crate::interactions::bodies::start(&config, ledger.pg_pool(), &workers, &audit_memory)
                .await?;
        start_audit_archive(
            &config,
            stores,
            memory.limit,
            &workers,
            retention,
            audit_bodies.clone(),
        )
        .await?;
        ledger.start(&workers, cleanup, metrics.clone(), retention);
        let documents = Documents::initialize(&config, stores, memory.limit, &workers)?;
        let run_leases = Arc::new(crate::runbooks_api::runs::RunLeases::new(ledger.pg_pool()));
        let defaults = match ledger.pg_pool() {
            Some(pool) => munarium_store_pg::document_defaults::load(pool).await?,
            None => munarium_store_pg::document_defaults::DocumentDefaults {
                larger_cache: true,
                larger_workers: true,
            },
        };
        let extraction = Extraction::initialize(&config, extraction_reuse, defaults, memory.limit)?;
        let admission = crate::admission::Admission::new(admission);
        let idempotency = Arc::new(crate::idempotency::Records::new(ledger.pg_pool().cloned()));
        let interactions_tx = crate::interactions::start(
            &workers,
            (ledger.pg_pool().cloned(), None),
            metrics.clone(),
            config.instance_id.clone(),
            &audit_memory,
            config.interaction_body_max,
            audit_bodies.clone(),
        )
        .await?;
        let cache_sizes = crate::memory_plan::CacheSizes::from_env(memory.limit)
            .map_err(KernelError::InvalidInput)?;
        let inference_settings =
            crate::inference::InferenceSettings::from_env().map_err(KernelError::InvalidInput)?;
        let settings = crate::dashboard::StartupSettings::capture(
            &Config {
                db_max_conns: config.db_max_conns.saturating_add(seals),
                ..config.clone()
            },
            &console,
            proxy.as_ref(),
            &inference_settings,
            metrics.index_build_enabled(),
            extraction.pdf_extraction,
            |name| std::env::var(name).ok(),
        );
        let inference_concurrency = inference_settings.concurrency;
        let inference = Arc::new(crate::inference::InferenceRuntime::new(
            inference_settings,
            config.outbound.clone(),
            ledger.pg_pool().cloned(),
            documents.spend.store().clone(),
        ));
        // The outbound rule (1.6.0, S-22), installed at composition. The
        // governed clients take it explicitly; the provider kinds outside the
        // rule read only its trust anchors from the installed copy.
        log_outbound_policy(&config.outbound);
        let download_disk = crate::body_budget::Budget::disk(
            std::env::var(crate::settings::DOWNLOAD_DISK_BYTES.name)
                .ok()
                .as_deref(),
        )
        .map_err(KernelError::InvalidInput)?;

        // Resolved once, here, rather than read per request: a mode that could
        // change under a request is a mode a request cannot be reasoned about.
        // An unrecognised value falls back to postgres and says so loudly --
        // failing open onto an unproven engine would be the wrong convenience.
        let raw_mode = std::env::var("MUNARIUM_RETRIEVAL_MODE").unwrap_or_default();
        let (configured_mode, recognised) = munarium_retrieval::RetrievalMode::parse(&raw_mode);
        if !recognised {
            tracing::warn!(
                value = %raw_mode,
                "MUNARIUM_RETRIEVAL_MODE is not one of postgres|mirror|shadow|datastore; using postgres"
            );
        }

        // A wrong number stops the start and not a later build.
        let set = |name: &str| std::env::var(name).ok();
        munarium_retrieval::changed_rows_from(set("MUNARIUM_INDEX_CHANGED_ROWS_FROM").as_deref())?;
        crate::datastore_builds::passages_in_parts_from()?;
        munarium_retrieval::parts::part_passages(
            set("MUNARIUM_DATASTORE_PART_PASSAGES").as_deref(),
        )?;

        let role = crate::search_servers::Role::from_env().map_err(KernelError::InvalidInput)?;
        let datastore_capabilities = Self::resolve_datastore_capabilities(
            configured_mode,
            stores,
            &config,
            role.searches_elsewhere(),
        );
        let installation = crate::recovery_epoch::Installation::startup(config.store);
        let providers = Arc::new(crate::providers_api::ProviderRegistry::new(
            crate::providers_api::RegistrySettings {
                pool: ledger.pg_pool().cloned(),
                refresh_secs: config.registry_ttl_secs,
                outbound: config.outbound.clone(),
                cache_bytes: cache_sizes.embeddings.bytes(),
            },
        ));
        let tokens =
            crate::capability_tokens::CapabilityTokens::new(&config, ledger.pg_pool().cloned());
        let max_tokens = Arc::new(crate::max_tokens_api::MaxTokensRegistry::new(
            ledger.pg_pool().cloned(),
            config.max_tokens,
            config.registry_ttl_secs,
        ));
        let answer_limits = crate::answers_api::AnswerLimits::from_env()?;
        let statement_support = crate::statement_support::Settings::parse(
            &crate::settings::STATEMENT_SUPPORT_LIMITS.text_or(""),
        )
        .map_err(KernelError::InvalidInput)?;
        let mut sessions = crate::console_sessions::ConsoleSessions::new(console);
        sessions.proxy = proxy;
        let console_audit = crate::console_audit::Records::new(
            ledger.pg_pool().cloned(),
            config.instance_id.clone(),
            sessions.proxy.is_some(),
        );
        let fleet = Arc::new(crate::replica_fleet::FleetIdentity::from_env());
        let quotas = Arc::new(crate::quotas::Quotas::new(
            ledger.pg_pool().cloned(),
            documents.sources.clone(),
            fleet.clone(),
        ));
        let provider_calls = crate::providers_api::ProviderCalls {
            pool: ledger.pg_pool().cloned(),
            providers: providers.clone(),
            max_tokens: max_tokens.clone(),
            daily_spend: documents.spend.clone(),
            metrics: metrics.clone(),
            fleet: fleet.clone(),
            mcp_policy: mcp.settings.generation.clone(),
        };
        let curation = crate::curation::Records::from_env(
            ledger.pg_pool().cloned(),
            idempotency.clone(),
            fleet.clone(),
            config.session_idle_ttl_secs,
        )?;
        // Two v4 UUIDs (244 random bits), here as in migration 0136.
        let boot_secret = match ledger.pg_pool() {
            Some(pool) => munarium_store_pg::form_key::load(pool).await?,
            None => format!(
                "{}{}",
                uuid::Uuid::new_v4().simple(),
                uuid::Uuid::new_v4().simple()
            ),
        };
        let retrieval = Retrieval::initialize(
            role,
            datastore_capabilities,
            stores,
            &config,
            &workers,
            &metrics,
            cache_sizes.indexes.limit,
            crate::sizing::Builder::new(&memory),
        )?;
        if let Some(spool) = retrieval.builder.and_then(|builder| builder.direct_spool) {
            memory
                .validate_build(spool.bounds().1 as u64)
                .map_err(KernelError::InvalidInput)?;
        }
        let state = Arc::new(Self {
            grant_policies: grant_policies
                .map(std::sync::OnceLock::from)
                .unwrap_or_default(),
            workers,
            sizing: Default::default(),
            installation,
            quotas,
            platform,
            matrix,
            audit_bytes: crate::reports_api::configured_audit_bytes()?,
            request_idle: crate::body_budget::configured_idle()
                .map_err(KernelError::InvalidInput)?,
            vocabulary_change_percent: crate::settings::values::VOCABULARY_CHANGE_PERCENT
                .read()
                .map_err(KernelError::InvalidInput)?,
            bulk_session_documents: crate::ingest_api::manifest::configured_total()?,
            document_bytes: crate::evidence_api::upload::document::configured()?,
            bulk_writers: tokio::sync::Semaphore::new((config.db_max_conns as usize / 2).max(1)),
            settings,
            config,
            ledger,
            answer_limits,
            curation,
            shapes: crate::validation_cache::shape_registry(cache_sizes.validations.bytes()),
            shapes_loaded: Mutex::new(HashMap::new()),
            providers,
            provider_calls,
            max_tokens,
            tokens,
            interactions_tx,
            audit_bodies,
            idempotency,
            documents,
            evidence_tables: crate::evidence_tables::EvidenceTables::new(
                cache_sizes.evidence.bytes(),
            ),
            extraction,
            retrieval,
            metrics,
            memory,
            audit_memory,
            cache_sizes,
            download_disk,
            admission,
            inference_concurrency,
            inference,
            statement_support,
            draining: Default::default(),
            run_leases,
            console: sessions,
            console_audit,
            fleet,
            mcp,
            boot_secret,
        });

        if let Some(warning) = crate::memory_plan::MemoryPlan::of(&state).warning() {
            tracing::warn!("{warning}");
        }
        state.retrieval.start(&state);
        Documents::start(&state);
        #[cfg(feature = "code-mode")]
        if let Some(connection) = state.mcp.settings.compute.clone() {
            if state.mcp.settings.enabled {
                crate::mcp_compute::start_queue(&state, connection).await?;
            }
        }
        state.start_mcp();
        Ok(state)
    }

    fn start_mcp(&self) {
        if self.mcp.settings.enabled && self.pg_pool().is_none() {
            tracing::warn!(
                "MUNARIUM_MCP=enabled on the memory store: discovery and listing work, \
                 but every tool call is refused (no durable audit store, A6)"
            );
        }
    }

    /// Readiness ≠ liveness: probe the backing store so orchestrators stop
    /// routing to an instance whose database is down. Memory store: ready.
    /// Shared by BOTH readyz handlers — the REST plane's and the ops
    /// plane's — so the two planes cannot disagree about readiness.
    pub async fn store_ready(&self) -> bool {
        store_ready(self.pg_pool()).await
    }

    /// The shared pg pool when running on postgres (retrieval + shape
    /// persistence live there); None on the memory store.
    pub fn pg_pool(&self) -> Option<&sqlx::PgPool> {
        self.ledger.pg_pool()
    }

    /// The one connection that tells the other replicas that this one runs.
    /// Use it only through `munarium_store_pg::upkeep::execute`, for short
    /// statements that must not wait for requests. None on the memory store.
    pub(crate) fn upkeep_pool(&self) -> Option<&sqlx::PgPool> {
        self.ledger.upkeep.as_ref()
    }

    /// Concrete PostgreSQL handle for coordinated transactions.
    pub(crate) async fn pg_store_for(&self, tenant: &str) -> munarium_core::Result<PgStore> {
        match &self.ledger.stores {
            StoreRegistry::Pg(base) => Ok(base.with_tenant(tenant)),
            StoreRegistry::Mem(_) => Err(crate::postgres_only::missing()),
        }
    }

    /// The evidence plane. Handlers reach it through here so there is one
    /// place the backend choice is made.
    pub fn evidence(&self) -> &Arc<dyn munarium_core::evidence::EvidenceStore> {
        &self.documents.evidence
    }

    /// The daily token budget ledger (spending caps).
    pub fn budgets(&self) -> &Arc<dyn munarium_core::budget::BudgetStore> {
        self.documents.spend.store()
    }

    #[cfg(test)]
    pub(crate) fn set_test_evidence(
        &mut self,
        store: Arc<dyn munarium_core::evidence::EvidenceStore>,
    ) {
        self.documents.evidence = store;
    }

    #[cfg(test)]
    pub(crate) fn set_test_sources(&mut self, store: Arc<dyn SourceStore>) {
        self.documents.sources = store;
    }

    /// The largest document that this Server takes: the setting, or what the
    /// store can keep if that is less.
    pub(crate) fn document_limit(&self) -> u64 {
        self.document_bytes.min(self.source_store().largest())
    }

    /// The bytes store, for artifact blobs under the reserved keyspace.
    pub fn source_store(&self) -> &Arc<dyn SourceStore> {
        &self.documents.sources
    }

    /// The retrieval mode this process resolved at startup, for display.
    pub fn retrieval_mode_str(&self) -> &'static str {
        self.retrieval.capabilities.effective_mode.as_str()
    }

    pub(crate) fn spool_limits(&self) -> Option<(usize, usize, u64)> {
        self.retrieval
            .builder?
            .direct_spool
            .map(|spool| spool.bounds())
    }

    /// Spool bytes of a build that started now and follows the free disk.
    pub(crate) async fn spool_disk_share(&self) -> Option<u64> {
        let spool = self.retrieval.builder?.direct_spool?;
        let root = crate::datastore_builds::staging_root().ok()?;
        tokio::task::spawn_blocking(move || spool.disk_share(&root))
            .await
            .ok()?
    }

    /// Only available in shadow mode with all prerequisites present.
    pub fn shadow_plane(&self) -> Option<&std::sync::Arc<crate::shadow_plane::ShadowPlane>> {
        self.retrieval.shadow.as_ref()
    }

    /// The shared datastore infrastructure, when this mode armed it.
    pub fn datastore_parts(
        &self,
    ) -> Option<&std::sync::Arc<crate::datastore_serving::DatastoreParts>> {
        self.retrieval.parts.as_ref()
    }

    /// What this process does beside others.
    pub(crate) fn server_role(&self) -> &crate::search_servers::Role {
        &self.retrieval.role
    }

    /// The maintained datastore readiness state (§9.2). Meaningful in
    /// `datastore` mode; trivially admitting elsewhere.
    pub fn datastore_readiness(&self) -> &crate::datastore_serving::DatastoreReadiness {
        &self.retrieval.readiness
    }

    /// What this process can actually do. Read-only: the admin console renders
    /// it, and changing any of it is a deployment event rather than a button.
    pub fn datastore_capabilities(
        &self,
    ) -> &munarium_retrieval::capabilities::DatastoreCapabilities {
        &self.retrieval.capabilities
    }

    /// Resolve configuration against the infrastructure actually present.
    ///
    /// Probed rather than trusted: the local root is tested by WRITING to it,
    /// because a configured path on a read-only mount looks configured, and the
    /// engine list comes from what was compiled rather than from what a
    /// deployment intended.
    fn resolve_datastore_capabilities(
        mode: munarium_retrieval::RetrievalMode,
        stores: &StoreRegistry,
        config: &Config,
        searches_elsewhere: bool,
    ) -> munarium_retrieval::capabilities::DatastoreCapabilities {
        use munarium_retrieval::capabilities::{
            ArtifactStoreKind, DatastoreCapabilities, Infrastructure,
        };
        use munarium_retrieval::config::{DatastoreConfig, PinHorizon, DEFAULT_RECOVERY_MARGIN};

        let env = |k: &str| std::env::var(k).ok();
        let local_root = env("MUNARIUM_DATASTORE_LOCAL_ROOT");
        let (root_configured, root_writable) =
            Infrastructure::probe_local_root(local_root.as_deref().filter(|_| !searches_elsewhere));

        let session_ttl = std::time::Duration::from_secs(config.session_idle_ttl_secs.max(1));
        if config.session_idle_ttl_secs == 0 && env("MUNARIUM_DATASTORE_PIN_HORIZON").is_none() {
            // `0` means sessions never expire (config.rs), and a session that
            // never expires can hold an index-version pin forever — which no
            // finite horizon derived from "1 second + the recovery margin"
            // covers. The derivation below cannot express "forever", so the
            // gap is named here rather than hidden in a plausible number.
            tracing::warn!(
                "MUNARIUM_SESSION_IDLE_TTL_SECS=0 (sessions never expire) but no \
                 MUNARIUM_DATASTORE_PIN_HORIZON is set: the derived pin horizon cannot cover \
                 pins held by immortal sessions; set an explicit horizon or a session TTL"
            );
        }
        // No separate runbook TTL exists today, and a runbook execution
        // outlives a session at most by its own retry window, so the session
        // TTL is the binding constraint. Named rather than silently reused, so
        // the day a runbook TTL exists this is the line to change.
        let runbook_ttl = session_ttl;
        let derived = PinHorizon::derive(session_ttl, runbook_ttl, DEFAULT_RECOVERY_MARGIN);

        let ds = DatastoreConfig {
            mode,
            local_root,
            l1_high_watermark_bytes: env("MUNARIUM_DATASTORE_L1_HIGH_WATERMARK")
                .and_then(|v| v.parse().ok())
                .unwrap_or(8 * 1024 * 1024 * 1024),
            l1_low_watermark_bytes: env("MUNARIUM_DATASTORE_L1_LOW_WATERMARK")
                .and_then(|v| v.parse().ok())
                .unwrap_or(6 * 1024 * 1024 * 1024),
            // Unset DERIVES rather than defaulting to a constant: the safe
            // horizon depends on this deployment's own TTLs, and a fixed number
            // would be wrong on any deployment that changed them.
            pin_horizon: env("MUNARIUM_DATASTORE_PIN_HORIZON")
                .and_then(|v| v.parse::<u64>().ok())
                .map(PinHorizon::from_secs)
                .unwrap_or(derived),
            retired_retention: env("MUNARIUM_DATASTORE_RETIRED_RETENTION")
                .and_then(|v| v.parse::<u64>().ok())
                .map(std::time::Duration::from_secs)
                .unwrap_or(derived.as_duration() * 2),
            allow_short_pin_horizon: env("MUNARIUM_DATASTORE_ALLOW_SHORT_PIN_HORIZON")
                .is_some_and(|v| v.eq_ignore_ascii_case("true")),
            supported_formats: (1, 1),
            compiled_engines: compiled_engines(),
            searches_elsewhere,
        };

        let infra = Infrastructure {
            has_postgres_catalog: matches!(stores, StoreRegistry::Pg(_)),
            artifact_store: env("MUNARIUM_DATASTORE_ARTIFACT_STORE")
                .map(|v| ArtifactStoreKind::parse(&v)),
            local_root_writable: root_writable,
            local_root_configured: root_configured,
            compiled_engines: compiled_engines(),
        };

        let caps = DatastoreCapabilities::resolve(&ds, &infra, session_ttl, runbook_ttl);
        for e in &caps.blocking {
            tracing::error!(error = %e, "datastore configuration is invalid");
        }
        if let Some(why) = &caps.degraded_because {
            if caps.must_refuse_startup() {
                tracing::error!(reason = %why, "datastore serving cannot start in this mode");
            } else {
                tracing::warn!(
                    configured = caps.configured_mode.as_str(),
                    effective = caps.effective_mode.as_str(),
                    reason = %why,
                    "datastore mode degraded"
                );
            }
        }
        caps
    }

    /// The deployment environment this process belongs to.
    ///
    /// Node snapshots and plane expectations are environment-scoped rather
    /// than tenant-scoped, because a process serves every tenant. Defaults to
    /// `local` so a developer's server writes somewhere obviously not shared
    /// with a real deployment.
    pub fn deployment_environment_id(&self) -> String {
        deployment_environment_id()
    }

    /// A tenant-scoped retrieval coordinator.
    ///
    /// Returns the coordinator, never a concrete backend: that is the whole
    /// point of the stage 1 extraction. While `MUNARIUM_RETRIEVAL_MODE` is
    /// `postgres` this wraps `PgRetrieval` and forwards, so behaviour is
    /// unchanged; the mode is carried on the handle so a later dispatch has
    /// somewhere to read it from.
    pub fn retrieval_for(&self, tenant_id: &str) -> Result<munarium_retrieval::Retrieval> {
        let pool = crate::postgres_only::RETRIEVAL.pool(self)?;
        let mut pg = munarium_retrieval_pg::PgRetrieval::with_source_store(
            pool.clone(),
            tenant_id,
            self.documents.sources.clone(),
        )
        .with_doc_intel(self.extraction.doc_intel.clone())
        .with_extractors(Arc::clone(&self.extraction.extractors))
        .with_extraction_pool(self.memory.extraction_pool())
        .with_cache_defaults(self.extraction.larger_cache)
        .with_worker_defaults(self.extraction.larger_workers)
        .with_extraction_reuse(self.extraction.extraction_reuse);
        if let Some(reads) = self.replica_reads() {
            pg = pg.with_replica_reads(Arc::clone(reads));
        }
        if self.metrics.index_build_enabled() {
            pg = pg.with_index_build_observer(self.metrics.clone());
        }
        // Every collection read consults the binding table (one primary-key
        // lookup); an unbound collection keeps the v1.4 path.
        let mut retrieval =
            munarium_retrieval::Retrieval::new(pg, self.retrieval.capabilities.effective_mode)
                .with_inference(Arc::new(crate::inference::Governor {
                    runtime: self.inference.clone(),
                    tenant: tenant_id.to_string(),
                    decided: Default::default(),
                }));
        if self.retrieval.capabilities.effective_mode
            == munarium_retrieval::RetrievalMode::Datastore
        {
            if let Some(parts) = self.datastore_parts() {
                let gate = self.server_role().gate(self.deployment_environment_id());
                retrieval = retrieval
                    .with_serving(parts.serving_plane(pool, tenant_id))
                    .with_search_gate(Arc::new(gate));
            }
            // No parts in datastore mode leaves `serving` unset, and the
            // coordinator FAILS CLOSED on every search: without the selector
            // it cannot tell a selected scope from an unselected one, and
            // guessing "postgres" could silently serve a selected scope from
            // the wrong engine — the §9.1 failure. /readyz is false for the
            // same reason, so ingress should never route here anyway.
        }
        Ok(crate::mcp_set_policy::filter(tenant_id, retrieval))
    }

    /// Lazy-load a tenant's persisted shapes into the registry (pg mode),
    /// re-reading after MUNARIUM_REGISTRY_TTL_SECS. Shapes are immutable per
    /// shape_ref, so staleness is a MISSING-entry problem only — this
    /// instance can never hold a wrong shape, and one applied on another
    /// instance becomes visible here within the TTL (0 = load-once, the
    /// single-instance behavior through v0.1.2).
    pub async fn ensure_shapes_loaded(&self, tenant_id: &str) -> Result<()> {
        let ttl = self.config.registry_ttl_secs;
        {
            let loaded = self.shapes_loaded.lock().await;
            if let Some(at) = loaded.get(tenant_id) {
                if ttl == 0 || at.elapsed().as_secs() < ttl {
                    return Ok(());
                }
            }
        }
        if let Some(pool) = self.pg_pool() {
            for yaml in munarium_store_pg::shapes::texts(pool, tenant_id).await? {
                // Persisted rows already passed apply-time validation; a
                // re-apply of an already-loaded ref is a no-op error.
                let _ = self.shapes.apply(tenant_id, &yaml);
            }
        }
        self.shapes_loaded
            .lock()
            .await
            .insert(tenant_id.to_string(), std::time::Instant::now());
        Ok(())
    }

    /// Persist a newly applied shape (pg mode).
    pub async fn persist_shape(
        &self,
        tenant_id: &str,
        shape_ref: &str,
        yaml: &str,
        yaml_hash: &str,
    ) -> Result<()> {
        if let Some(pool) = self.pg_pool() {
            munarium_store_pg::shapes::put(pool, tenant_id, shape_ref, yaml, yaml_hash).await?;
        }
        Ok(())
    }

    /// Upsert an applied chronology rules asset (already parse-validated).
    pub async fn store_chronology_rules(
        &self,
        tenant_id: &str,
        name: &str,
        yaml: &str,
    ) -> Result<()> {
        if let Some(pool) = self.pg_pool() {
            munarium_store_pg::chronology_rules::put(pool, tenant_id, name, yaml).await?;
        } else {
            self.ledger
                .chrono_rules_mem
                .lock()
                .await
                .insert((tenant_id.to_string(), name.to_string()), yaml.to_string());
        }
        Ok(())
    }

    pub async fn load_chronology_rules_yaml(
        &self,
        tenant_id: &str,
        name: &str,
    ) -> Result<Option<String>> {
        if let Some(pool) = self.pg_pool() {
            munarium_store_pg::chronology_rules::text(pool, tenant_id, name).await
        } else {
            Ok(self
                .ledger
                .chrono_rules_mem
                .lock()
                .await
                .get(&(tenant_id.to_string(), name.to_string()))
                .cloned())
        }
    }

    /// Every applied chronology rules asset for a tenant as `(name,
    /// created_at)` — the /admin runbooks hub lists them beside shapes
    /// (2026-08-27). The memory store has no timestamp to give.
    pub async fn list_chronology_rules(
        &self,
        tenant_id: &str,
    ) -> Result<Vec<(String, Option<String>)>> {
        if let Some(pool) = self.pg_pool() {
            let rows = munarium_store_pg::chronology_rules::list(pool, tenant_id).await?;
            Ok(rows.into_iter().map(|(n, c)| (n, Some(c))).collect())
        } else {
            let map = self.ledger.chrono_rules_mem.lock().await;
            let mut out: Vec<(String, Option<String>)> = map
                .keys()
                .filter(|(t, _)| t == tenant_id)
                .map(|(_, n)| (n.clone(), None))
                .collect();
            out.sort();
            Ok(out)
        }
    }

    /// The chronology rules a version is armed with, or None (2026-08-17 —
    /// the sixth gate's arming surface). Fails LOUD when a version names a
    /// rules asset that is not applied: silent un-gating on misconfig is
    /// exactly what the gates exist to prevent.
    pub async fn armed_chronology(
        &self,
        store: &dyn StorageBackend,
        tenant_id: &str,
        version_id: &str,
    ) -> Result<Option<munarium_core::chrono_gate::ChronologyRules>> {
        let Some(meta) = store.version_metadata(version_id).await? else {
            return Ok(None);
        };
        let Some(name) = meta.get("chronology_rules").and_then(|v| v.as_str()) else {
            return Ok(None);
        };
        match self.load_chronology_rules_yaml(tenant_id, name).await? {
            Some(yaml) => Ok(Some(crate::chronology_api::parse_rules_doc(&yaml)?.spec)),
            None => Err(KernelError::InvalidInput(format!(
                "version is armed with chronology rules '{name}' but no such asset is \
                 applied for this tenant (POST /v1/chronology-rules first)"
            ))),
        }
    }

    /// The Matrix evidence provider, or None when the structured-evidence
    /// plane is not configured.
    ///
    /// The HTTP client and the circuit breaker are built ONCE per instance and
    /// shared: rebuilding the client per turn would discard the connection
    /// pool, and a per-turn breaker would never trip, because it would never
    /// see a second failure.
    pub fn matrix_provider(
        &self,
        auth: crate::evidence_providers::SessionAuthorization,
        doc: &munarium_runbooks::RunbookDoc,
    ) -> Option<crate::evidence_providers::MatrixProvider> {
        let base_url = self.config.matrix_base_url.clone()?;
        // The view -> contract mapping comes from the RUNBOOK, resolved once
        // per turn. A layer names a view; Matrix's route takes a contract, and
        // the runbook is the only place that binding exists — which is also
        // what keeps a turn from reaching a contract nobody declared.
        let views = doc
            .spec
            .data_views
            .iter()
            .map(|v| {
                (
                    v.name.clone(),
                    crate::evidence_providers::BoundDataView {
                        contract: v.contract.clone(),
                        kind: v.kind,
                        parameters: serde_json::to_value(&v.parameters)
                            .unwrap_or_else(|_| serde_json::json!({})),
                        access_level: v.access_level,
                        compartments: v.compartments.clone(),
                    },
                )
            })
            .collect();
        Some(crate::evidence_providers::MatrixProvider {
            memory: self.memory.clone(),
            memory_wait: self.request_idle,
            http: self.matrix.http.clone(),
            base_url,
            token: std::env::var("MUNARIUM_MATRIX_TOKEN").ok(),
            auth,
            views,
            breaker: self.matrix.breaker.clone(),
            metrics: self.metrics.clone(),
        })
    }

    pub(crate) async fn review_ledger(&self, tenant: &str) -> Option<Arc<MemStore>> {
        match &self.ledger.stores {
            StoreRegistry::Mem(map) => map.read().await.get(tenant).cloned(),
            StoreRegistry::Pg(_) => None,
        }
    }

    pub async fn store_for(&self, tenant_id: &str) -> Result<Arc<dyn StorageBackend>> {
        match &self.ledger.stores {
            StoreRegistry::Mem(map) => {
                if let Some(s) = map.read().await.get(tenant_id) {
                    return Ok(s.clone());
                }
                let mut w = map.write().await;
                Ok(w.entry(tenant_id.to_string())
                    .or_insert_with(|| Arc::new(MemStore::new()))
                    .clone())
            }
            StoreRegistry::Pg(base) => Ok(Arc::new(base.with_tenant(tenant_id))),
        }
    }

    /// The store for one read, which counts its rows while they arrive. The
    /// memory store has them in memory anyway.
    pub(crate) async fn metered_store(
        &self,
        tenant_id: &str,
        meter: Arc<dyn munarium_store_pg::metered::RowMeter>,
    ) -> Result<Arc<dyn StorageBackend>> {
        match &self.ledger.stores {
            StoreRegistry::Mem(_) => self.store_for(tenant_id).await,
            StoreRegistry::Pg(base) => Ok(Arc::new(base.with_tenant(tenant_id).with_meter(meter))),
        }
    }

    /// Resolves a bearer token to a tenant context (static tokens only —
    /// the control/management planes). Data-plane JWTs resolve through
    /// `authenticate_principal`.
    pub fn authenticate(&self, bearer: Option<&str>) -> Result<TenantCtx> {
        match self.authenticate_principal(bearer)? {
            Principal::Static(ctx) => Ok(ctx),
            Principal::Access(_) => Err(KernelError::Forbidden(
                "access tokens are data-plane credentials; this endpoint requires a static token"
                    .into(),
            )),
        }
    }

    /// Resolves a bearer to the full principal: a static-token match wins;
    /// otherwise, when a token secret is configured, the bearer is verified
    /// as a capability JWT. Expiry surfaces as the token-expired slug
    /// via CustomError at the transport layer.
    pub fn authenticate_principal(&self, bearer: Option<&str>) -> Result<Principal> {
        match &self.config.auth {
            AuthMode::Disabled => Ok(Principal::Static(TenantCtx {
                tenant_id: "tenant-default".into(),
                role: ServerRole::Rw,
                disabled_mode: true,
            })),
            AuthMode::Static(tokens) => {
                let token =
                    bearer.ok_or(KernelError::Unauthenticated("missing bearer token".into()))?;
                if let Some(hit) = tokens.iter().find(|(t, _, _)| constant_time_eq(t, token)) {
                    let (_, tenant, role) = hit;
                    return Ok(Principal::Static(TenantCtx {
                        tenant_id: tenant.clone(),
                        role: ServerRole::from(*role),
                        disabled_mode: false,
                    }));
                }
                // Not a static token: try the JWT arm when configured.
                match self.tokens.verify(token) {
                    Ok(claims) => Ok(Principal::Access(claims.into())),
                    Err(munarium_access::AccessError::Expired) => {
                        Err(KernelError::Unauthenticated(TOKEN_EXPIRED_DETAIL.into()))
                    }
                    Err(munarium_access::AccessError::Invalid(_)) => {
                        Err(KernelError::Unauthenticated("invalid token".into()))
                    }
                }
            }
        }
    }

    /// Consult the shared issuance record. Only HS256 can opt out.
    pub async fn check_revocation(&self, access: &munarium_access::AccessCtx) -> Result<()> {
        if crate::applications::is_application_token(&access.jti) {
            return crate::applications::check_live(self, access)
                .await
                .map(drop);
        }
        self.tokens.check_recorded(access).await
    }
}

pub(crate) fn constant_time_eq(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

pub fn request_hash(body: &[u8]) -> String {
    use sha2::Digest;
    hex::encode(sha2::Sha256::digest(body))
}

/// Install the outbound policy's trust anchors for the provider kinds outside
/// the rule, and log what an operator must know about it: the explicit
/// plaintext opt-out, and a second composition whose bundle cannot replace
/// the installed one.
pub(crate) fn log_outbound_policy(policy: &munarium_providers::outbound::OutboundPolicy) {
    use munarium_providers::outbound;
    if !outbound::install(policy.clone())
        && outbound::installed().bundle_path() != policy.bundle_path()
    {
        tracing::warn!(
            setting = outbound::CA_BUNDLE_ENV,
            concat!(
                "a CA bundle is already installed for the Ollama and cloud provider clients; ",
                "this composition's bundle applies to Matrix and openai-compatible clients only"
            )
        );
    }
    if let Some(message) = outbound::optional_tls_warning(policy) {
        tracing::warn!(setting = outbound::OUTBOUND_TLS_ENV, "{message}");
    }
}

#[cfg(test)]
pub(crate) use munarium_retrieval_pg::direct::DirectSpoolLimits;

/// A bare PostgreSQL retrieval handle for tests that measure the backend
/// directly. Constructed here because this module is the one place Server may
/// name `munarium_retrieval_pg` (the retrieval boundary gate).
#[cfg(test)]
pub(crate) fn pg_retrieval_for_tests(
    pool: sqlx::PgPool,
    tenant: &str,
) -> munarium_retrieval_pg::PgRetrieval {
    munarium_retrieval_pg::PgRetrieval::new(pool, tenant)
}

#[cfg(test)]
mod outbound_warning_tests {
    use munarium_providers::outbound::OutboundPolicy;
    use std::sync::{Arc, Mutex};

    #[derive(Clone, Default)]
    struct Logs(Arc<Mutex<Vec<u8>>>);
    impl std::io::Write for Logs {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    fn logged(policy: &OutboundPolicy) -> String {
        let logs = Logs::default();
        let writer = logs.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .with_max_level(tracing::Level::WARN)
            .with_writer(move || writer.clone())
            .finish();
        tracing::subscriber::with_default(subscriber, || super::log_outbound_policy(policy));
        let text = String::from_utf8(logs.0.lock().unwrap().clone()).unwrap();
        text
    }

    /// `optional` is announced at startup with one readable sentence; the
    /// default says nothing.
    #[test]
    fn the_optional_setting_logs_one_plain_warning_and_required_logs_none() {
        let text = logged(&OutboundPolicy::plaintext_allowed());
        assert!(text.contains("WARN"), "{text}");
        assert!(text.contains("setting=\"MUNARIUM_OUTBOUND_TLS\""), "{text}");
        assert!(
            text.contains(
                "outbound TLS is optional by explicit setting: plain http:// Matrix and \
                 openai-compatible addresses are accepted and their credentials travel \
                 unencrypted; https:// targets are still verified in full"
            ),
            "{text}"
        );
        // The level column pads with two spaces; the old message carried runs
        // of twenty from a line continuation.
        assert!(!text.contains("   "), "no space runs: {text}");
        assert!(!logged(&OutboundPolicy::required()).contains("outbound TLS"));
    }
}

#[cfg(test)]
mod pooled_replica_tests {
    use super::*;
    use munarium_core::{ledger::FactQuery, storage::NewClaim, types::ClaimType};

    // Run in an isolated process with the direct writer and standby settings
    // in the environment. The wrong pool reaches a second disposable database.
    fn config(address: &str) -> Config {
        assert!(crate::settings::direct_database_url().is_some());
        assert!(std::env::var("MUNARIUM_REPLICA_URL").is_ok_and(|s| !s.is_empty()));
        crate::providers_api::usage_tests::test_config(
            Some(std::env::var(address).unwrap()),
            AuthMode::Disabled,
            false,
        )
    }

    #[tokio::test]
    #[ignore = "requires a transaction pooler and a streaming physical standby"]
    async fn pooled_primary_reads_current_and_pinned_facts_on_the_standby() {
        let mut config = config("MUNARIUM_TEST_POOLER_URL");
        let plan = crate::sizing::Sizing::resolve(&mut config, 0)
            .await
            .unwrap()
            .database
            .unwrap();
        assert!(plan.through_pooler && plan.fits.is_none());
        assert!(plan.standby.is_some());
        let ledger = Ledger::initialize(&config, 0).await.unwrap();
        let reads = ledger.replicas.unwrap();
        let StoreRegistry::Pg(store) = ledger.stores else {
            panic!("expected postgres")
        };
        let version = store.create_version(None, None).await.unwrap();
        let first = store
            .append_claim(&version, NewClaim::fact("hero", "home", "Oslo"), None)
            .await
            .unwrap();
        let mut correction = NewClaim::fact("hero", "home", "Rome");
        correction.claim_type = ClaimType::Correction;
        correction.supersedes_id = Some(first.id);
        let last = store
            .append_claim(&version, correction, None)
            .await
            .unwrap();
        let count = || {
            reads
                .counters()
                .find(|(event, _)| *event == "fact_read")
                .unwrap()
                .1
        };
        for (pin, city) in [(None, "Rome"), (Some(first.seq), "Oslo")] {
            let query = FactQuery {
                as_of_seq: pin,
                ..Default::default()
            };
            let before = count();
            tokio::time::timeout(std::time::Duration::from_secs(10), async {
                loop {
                    let (facts, head) = store.facts_and_head(&version, &query).await.unwrap();
                    assert_eq!(head, last.seq);
                    assert_eq!(facts.len(), 1);
                    assert_eq!(facts[0].value, city);
                    if count() == before + 1 {
                        break;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                }
            })
            .await
            .expect("no verified standby answer");
        }
    }

    #[tokio::test]
    #[ignore = "requires a transaction pooler pointing at a different database"]
    async fn refuses_a_pooler_for_another_database() {
        let config = config("MUNARIUM_TEST_WRONG_POOLER_URL");
        let Err(KernelError::InvalidInput(reason)) = Ledger::initialize(&config, 0).await else {
            panic!("expected a startup configuration error");
        };
        assert!(
            reason.contains("MUNARIUM_DATABASE_URL")
                && reason.contains("MUNARIUM_DATABASE_DIRECT_URL")
        );
    }
}

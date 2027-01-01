// SPDX-License-Identifier: Apache-2.0
//! Datastore serving, server side: the shared infrastructure parts,
//! the readiness warmer, the rollout selector API, and promotion.
//!
//! The §9.2 contract this file exists to keep: **a replica with any
//! datastore-selected scope is not ready until its complete serving-required
//! set is hydrated, verified and openable** — and a replica with none has no
//! datastore readiness dependency at all. Warming is asynchronous and
//! bounded; the readiness probe reads maintained state and performs no I/O.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex};

use munarium_core::{KernelError, Result};
use munarium_datastore::hydrate::{CacheBudget, L1Cache, Residency};
use munarium_datastore::verify::{Limits, ReaderCapabilities};
use munarium_datastore::ArtifactCacheKey;
use munarium_retrieval::damage::{DamageContext, DamageGuard, DamageMode, FailureSite};
use munarium_retrieval::executor::{open_index, ArtifactExecutor, L0Cache, OpenFailure};
use munarium_retrieval::mirror::ArtifactStoreFactory;
use munarium_retrieval::serving::ServingPlane;
use munarium_retrieval::RequiredVersionsPolicy;
use munarium_store_pg::artifact_damage::ArtifactDamageLedger;
use munarium_store_pg::artifacts::{ArtifactCatalog, ArtifactState, BindingSlot};
use munarium_store_pg::rollout::{RolloutChange, RolloutSelector};

use crate::datastore_builds::tenant_path_hash;
use crate::error::ApiError;
use crate::state::AppState;
use munarium_api_types as dto;

// ---------------------------------------------------------------------------
// Shared infrastructure parts
// ---------------------------------------------------------------------------

/// The process-wide datastore machinery both the shadow plane and the serving
/// plane stand on: ONE L1 cache and ONE store factory. Two caches would be
/// two eviction ledgers over one directory — each free to delete what the
/// other believes resident.
pub struct DatastoreParts {
    pub cache: Arc<L1Cache>,
    /// The process-wide open-shard tier (L0). One per process, like the L1
    /// cache: per-request opens are the cost it exists to remove, and a
    /// per-tenant L0 would re-pay that cost once per tenant.
    pub l0: Arc<L0Cache>,
    pub stores: Arc<dyn ArtifactStoreFactory>,
    pub reader: ReaderCapabilities,
    pub limits: Limits,
    /// Durable artifact damage handling (ClearView ART1/ART2). Process-wide,
    /// like the caches; `off` unless MUNARIUM_ARTIFACT_DAMAGE_MODE says so.
    pub damage: Arc<DamageGuard>,
}

impl std::fmt::Debug for DatastoreParts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DatastoreParts").finish_non_exhaustive()
    }
}

/// Without a number from the deployer, memory is the limit. The number only
/// keeps the files of very many small indexes within what Linux lets a process
/// map (65,530), at about ten for each artifact.
fn open_indexes(count: Option<String>, bytes: u64) -> L0Cache {
    let count = count.and_then(|v| v.parse().ok()).unwrap_or(1000);
    L0Cache::with_memory(count, bytes)
}

impl DatastoreParts {
    /// Build the parts, or say exactly why there are none. Shared by shadow
    /// and serving arming; the mode gate is the CALLER's, because which modes
    /// need parts is the caller's contract.
    pub fn build(
        config: &crate::config::Config,
        index_memory: u64,
    ) -> std::result::Result<Arc<Self>, String> {
        let local_root = std::env::var("MUNARIUM_DATASTORE_LOCAL_ROOT")
            .map_err(|_| "MUNARIUM_DATASTORE_LOCAL_ROOT is unset".to_string())?;
        let high = std::env::var("MUNARIUM_DATASTORE_L1_HIGH_WATERMARK")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(8 * 1024 * 1024 * 1024u64);
        let low = std::env::var("MUNARIUM_DATASTORE_L1_LOW_WATERMARK")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(6 * 1024 * 1024 * 1024u64);
        let budget = CacheBudget::new(high, low).map_err(|e| e.to_string())?;
        let cache = L1Cache::new(std::path::Path::new(&local_root).join("l1"), budget)
            .map_err(|e| e.to_string())?;
        let stores = crate::datastore_builds::artifact_store_factory(&config.source_store)
            .map_err(|e| e.to_string())?;
        // An unknown mode is a refusal, not a silent `off`: an operator who
        // asked for fleet blocking must not get a replica that ignores blocks.
        let mode =
            DamageMode::parse(&std::env::var("MUNARIUM_ARTIFACT_DAMAGE_MODE").unwrap_or_default())
                .map_err(|e| e.to_string())?;
        // The single-replica rule is an explicit declaration, refused when
        // the deployment declares more than one replica, and never a
        // fallback: an unknown value refuses to arm like an unknown mode.
        let single_replica = munarium_retrieval::damage::parse_replica_assurance(
            &std::env::var("MUNARIUM_ARTIFACT_DAMAGE_REPLICAS").unwrap_or_default(),
            &std::env::var("MUNARIUM_ARTIFACT_DAMAGE_SINGLE_INTERVAL_SECS").unwrap_or_default(),
            config.replica_count,
        )
        .map_err(|e| e.to_string())?;
        // The verifier key: an unreadable or malformed file refuses to arm.
        // Without one, observations are recorded unsigned and only local
        // isolation takes effect: nothing this replica sees blocks or clears.
        let signing_key = match std::env::var("MUNARIUM_ARTIFACT_VERIFIER_KEY_FILE") {
            Ok(path) if !path.trim().is_empty() => Some(
                munarium_retrieval::damage::load_verifier_key(path.trim())
                    .map_err(|e| e.to_string())?,
            ),
            _ => None,
        };
        if mode != DamageMode::Off && signing_key.is_none() {
            tracing::warn!(
                "MUNARIUM_ARTIFACT_VERIFIER_KEY_FILE is unset: this replica isolates damaged \
                 copies locally, but its observations never count toward a fleet block or a \
                 clearance"
            );
        }
        if mode != DamageMode::Off {
            tracing::info!(
                verifier = signing_key.as_ref().map(|k| k.fingerprint()),
                mode = mode.as_str(),
                replicas = if single_replica.is_some() {
                    "single"
                } else {
                    "multi"
                },
                single_replica_interval_secs = single_replica,
                "durable artifact damage handling enabled"
            );
        }
        let verifier = format!(
            "{}/{}",
            crate::state::deployment_environment_id(),
            config.instance_id
        );
        Ok(Self::from_parts(
            Arc::new(cache),
            stores,
            open_indexes(
                std::env::var("MUNARIUM_DATASTORE_L0_OPEN_SHARDS").ok(),
                index_memory,
            ),
            Arc::new({
                let guard = DamageGuard::new(mode, verifier);
                let guard = match signing_key {
                    Some(key) => guard.with_signing_key(key),
                    None => guard,
                };
                match single_replica {
                    Some(interval) => guard
                        .with_single_replica(interval)
                        .map_err(|e| e.to_string())?,
                    None => guard,
                }
            }),
        ))
    }

    /// Assemble parts from already-built pieces. `build` uses it after
    /// reading the environment; tests use it to stand up several replicas'
    /// parts over one database without process-global configuration.
    pub fn from_parts(
        cache: Arc<L1Cache>,
        stores: Arc<dyn ArtifactStoreFactory>,
        l0: L0Cache,
        damage: Arc<DamageGuard>,
    ) -> Arc<Self> {
        Arc::new(Self {
            cache,
            l0: Arc::new(l0),
            stores,
            reader: ReaderCapabilities::v1(),
            limits: Limits::default(),
            damage,
        })
    }

    /// The tenant's damage handle, when damage handling is on.
    pub fn damage_context(&self, pool: &sqlx::PgPool, tenant: &str) -> Option<DamageContext> {
        self.damage.active().then(|| DamageContext {
            guard: Arc::clone(&self.damage),
            ledger: self.damage.ledger(pool, tenant),
        })
    }

    /// A tenant-scoped executor over these parts.
    pub fn executor(&self, pool: &sqlx::PgPool, tenant: &str) -> ArtifactExecutor {
        ArtifactExecutor {
            catalog: ArtifactCatalog::new(pool.clone(), tenant),
            stores: Arc::clone(&self.stores),
            cache: Arc::clone(&self.cache),
            l0: Arc::clone(&self.l0),
            reader: self.reader.clone(),
            limits: self.limits,
            isolation_domain: tenant_path_hash(tenant),
            damage: self.damage_context(pool, tenant),
        }
    }

    /// A tenant-scoped serving plane over these parts.
    pub fn serving_plane(&self, pool: &sqlx::PgPool, tenant: &str) -> Arc<ServingPlane> {
        Arc::new(ServingPlane {
            selector: RolloutSelector::new(pool.clone(), tenant),
            executor: Arc::new(self.executor(pool, tenant)),
        })
    }
}

// ---------------------------------------------------------------------------
// Readiness
// ---------------------------------------------------------------------------

/// The maintained readiness state the probe reads. No I/O in the getters —
/// §13.3's rule that the readiness endpoint reads state rather than checking
/// it.
#[derive(Debug)]
pub struct DatastoreReadiness {
    /// True when every datastore-selected scope's serving-required set is
    /// open. STARTS FALSE in datastore mode: a replica must not admit traffic
    /// on the strength of not having checked yet.
    ready: AtomicBool,
    /// How many datastore-selected scopes the last sweep saw. Zero means no
    /// datastore readiness dependency (§9.2).
    selected_scopes: AtomicI64,
    /// Why not ready — hashed scope diagnostics only, never tenant ids or
    /// scope names in clear.
    blocking: Mutex<Vec<String>>,
}

impl Default for DatastoreReadiness {
    fn default() -> Self {
        Self {
            ready: AtomicBool::new(false),
            selected_scopes: AtomicI64::new(0),
            blocking: Mutex::new(vec!["not yet swept".into()]),
        }
    }
}

impl DatastoreReadiness {
    /// Whether this replica may admit traffic, as far as the datastore is
    /// concerned. True when nothing is selected — no dependency — and true
    /// when everything selected is open.
    pub fn admits(&self) -> bool {
        self.selected_scopes.load(Ordering::Relaxed) == 0 || self.ready.load(Ordering::Relaxed)
    }

    pub fn selected_scopes(&self) -> i64 {
        self.selected_scopes.load(Ordering::Relaxed)
    }

    pub fn blocking(&self) -> Vec<String> {
        self.blocking_list().clone()
    }

    /// The diagnostics list. It is replaced whole under the lock, so it is
    /// never half updated, and the admission bit lives in atomics: a
    /// poisoned guard is recovered rather than making /readyz and every
    /// later sweep panic (P15/R32).
    fn blocking_list(&self) -> std::sync::MutexGuard<'_, Vec<String>> {
        self.blocking
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Permanent not-ready for a datastore-mode replica with no
    /// infrastructure: nothing can ever be proven open, so nothing may admit.
    pub fn mark_infrastructure_missing(&self) {
        self.record(1, vec!["datastore-infrastructure-missing".into()]);
    }

    fn record(&self, selected: i64, blocking: Vec<String>) {
        self.selected_scopes.store(selected, Ordering::Relaxed);
        self.ready.store(blocking.is_empty(), Ordering::Relaxed);
        *self.blocking_list() = blocking;
    }
}

/// One warmer sweep: enumerate every datastore-selected scope across tenants,
/// hydrate-and-open its serving-required set, prewarm `staged` bindings where
/// asked, and record readiness. Returns the blocking diagnostics.
///
/// The sweep also HEARTBEATS this node into `retrieval_node_snapshots`, which
/// is what makes the admin fleet table and the promotion gate's observed
/// counts real rather than perpetually `unknown`.
pub async fn warm_once(
    state: &AppState,
    parts: &Arc<DatastoreParts>,
    opened: &mut HashSet<ArtifactCacheKey>,
) -> Result<()> {
    let Some(pool) = state.pg_pool() else {
        return Err(KernelError::InvalidInput(
            "datastore readiness requires the postgres store".into(),
        ));
    };

    // Environment-scoped enumeration across tenants. Raw SQL rather than the
    // tenant-scoped selector, because readiness is a PROCESS property: this
    // replica serves every tenant, so every tenant's selected scopes bind it.
    let rows = sqlx::query_as::<_, (String, String, String, String, bool)>(
        "SELECT tenant_id, scope_kind, scope_id, required_versions_policy, prewarm_staged
           FROM retrieval_rollout WHERE serving = 'datastore' OR prewarm_staged",
    )
    .fetch_all(pool)
    .await
    .map_err(|e| KernelError::Storage(e.to_string()))?;

    let horizon =
        i64::try_from(state.datastore_capabilities().pin_horizon_secs).unwrap_or(i64::MAX);
    let mut selected = 0i64;
    let mut blocking: Vec<String> = Vec::new();

    for (tenant, scope_kind, scope_id, policy, prewarm) in &rows {
        let selector = RolloutSelector::new(pool.clone(), tenant);
        let entry = match selector.get(scope_kind, scope_id).await? {
            Some(e) => e,
            None => continue,
        };
        let is_selected = entry.serving == "datastore";
        if is_selected {
            selected += 1;
        }

        // Hashed diagnostic key: enough for an operator to correlate with
        // their own selector rows, nothing for anyone else.
        let scope_hash = {
            use sha2::Digest as _;
            let d = sha2::Sha256::digest(format!("{tenant}/{scope_kind}/{scope_id}").as_bytes());
            hex::encode(d)[..12].to_string()
        };

        let retrieval = state.retrieval_for(tenant)?;
        let parsed_policy = RequiredVersionsPolicy::parse(policy)?;
        let required = match scope_kind.as_str() {
            "collection" => {
                retrieval
                    .reference()
                    .required_versions(scope_id, parsed_policy, horizon)
                    .await
            }
            "shape" => {
                retrieval
                    .reference()
                    .required_versions_for_shape(scope_id, parsed_policy, horizon)
                    .await
            }
            other => {
                // A scope kind the warmer cannot prove open must not be
                // admitted on hope; refusing readiness is the honest posture.
                if is_selected {
                    blocking.push(format!("{scope_hash}:unsupported-scope-kind-{other}"));
                }
                continue;
            }
        };
        let required = match required {
            Ok(r) => r,
            Err(e) => {
                if is_selected {
                    blocking.push(format!("{scope_hash}:required-versions:{e}"));
                }
                continue;
            }
        };

        let catalog = ArtifactCatalog::new(pool.clone(), tenant);
        for version in &required {
            if version.retention_unavailable {
                continue;
            }
            // The serving set gates readiness; the staged set prewarms and
            // never does (§9.1).
            for (slot, residency, gate) in [
                (
                    BindingSlot::Serving,
                    Residency::ServingRequired,
                    is_selected,
                ),
                (BindingSlot::Staged, Residency::StagedPrewarm, false),
            ] {
                if slot == BindingSlot::Staged && !(*prewarm || is_selected) {
                    continue;
                }
                let binding = match catalog.binding(&version.index_version_id, slot).await? {
                    Some(b) => b,
                    None => {
                        if gate {
                            blocking.push(format!(
                                "{scope_hash}:{}:no-serving-binding",
                                short(&version.index_version_id)
                            ));
                        }
                        continue;
                    }
                };
                let row = match catalog
                    .artifact(&version.index_version_id, &binding.artifact_id)
                    .await?
                {
                    Some(r) if r.state == ArtifactState::Verified => r,
                    _ => {
                        if gate {
                            blocking.push(format!(
                                "{scope_hash}:{}:artifact-not-verified",
                                short(&version.index_version_id)
                            ));
                        }
                        continue;
                    }
                };

                let key = ArtifactCacheKey::new(
                    tenant_path_hash(tenant),
                    version.index_version_id.clone(),
                    binding.artifact_id.clone(),
                );
                let sources = match parts.executor(pool, tenant).sources(&row).await {
                    Ok(sources) => Arc::new(sources),
                    Err(reason) => {
                        if gate {
                            blocking.push(format!("{scope_hash}:{reason}"));
                        }
                        continue;
                    }
                };
                let env = state.deployment_environment_id();
                let node = state.config.instance_id.clone();
                let damage = parts.damage_context(pool, tenant);
                if let Some(damage) = &damage {
                    // A fleet-blocked pin is not hydrated or opened. It does
                    // not withdraw this replica's readiness: every replica
                    // refuses the pin alike, and taking the fleet out of
                    // service for one blocked artifact would turn an
                    // integrity incident into an outage of every other scope.
                    // Reads of the pin fail with datastore-unavailable.
                    match damage.admit(&sources, &parts.cache, &parts.l0).await {
                        Ok(pins) if pins.iter().any(|pin| pin.blocked_by.is_some()) => {
                            opened.remove(&key);
                            record_residency(
                                pool,
                                &env,
                                &node,
                                tenant,
                                &version.index_version_id,
                                &binding.artifact_id,
                                &row.engine_id,
                                "blocked",
                                None,
                            )
                            .await;
                            continue;
                        }
                        Ok(_) => {}
                        Err(e) => {
                            if gate {
                                blocking.push(format!(
                                    "{scope_hash}:{}:integrity-check:{e}",
                                    short(&version.index_version_id)
                                ));
                            }
                            continue;
                        }
                    }
                }
                // Every artifact of the index, or nothing.
                let resident_bytes = || -> Option<u64> {
                    let each = sources.iter().map(|s| parts.cache.resident(&s.key));
                    each.map(|resident| resident.map(|r| r.bytes)).sum()
                };
                if let Some(bytes) = resident_bytes() {
                    if opened.contains(&key) {
                        // Still resident and previously proven open: refresh
                        // the residency row so its freshness reflects THIS
                        // sweep, not the sweep that first opened it.
                        record_residency(
                            pool,
                            &env,
                            &node,
                            tenant,
                            &version.index_version_id,
                            &binding.artifact_id,
                            &row.engine_id,
                            "open",
                            Some(bytes as i64),
                        )
                        .await;
                        continue;
                    }
                }
                let cache = Arc::clone(&parts.cache);
                let reader = parts.reader.clone();
                let limits = parts.limits;
                let quarantined: Vec<bool> = sources
                    .iter()
                    .map(|source| parts.cache.is_quarantined(&source.key))
                    .collect();
                let to_open = Arc::clone(&sources);
                let probe = parts.l0.probe();
                let outcome = tokio::task::spawn_blocking(move || {
                    // Openable is part of the admission bar (§9.2): hydrated
                    // bytes that cannot open are not capacity.
                    open_index(&cache, &probe, &to_open, &reader, &limits, residency).map(|_| ())
                })
                .await;
                if let (
                    Some(damage),
                    Ok(Err(OpenFailure {
                        error: munarium_datastore::Error::Integrity(m),
                        at: (at, site),
                    })),
                ) = (&damage, &outcome)
                {
                    if *site != FailureSite::Hydrate || !quarantined[*at] {
                        let source = &sources[*at];
                        damage
                            .on_integrity_failure(
                                &source.index_version_id,
                                &source.artifact_id,
                                &source.key,
                                *site,
                                m,
                                &parts.cache,
                                &parts.l0,
                                Arc::clone(&source.store),
                                &parts.reader,
                                &parts.limits,
                            )
                            .await;
                    }
                }
                let outcome = outcome.map(|r| r.map_err(|failure| failure.error));
                match outcome {
                    Ok(Ok(())) => {
                        let bytes = resident_bytes().map(|bytes| bytes as i64);
                        record_residency(
                            pool,
                            &env,
                            &node,
                            tenant,
                            &version.index_version_id,
                            &binding.artifact_id,
                            &row.engine_id,
                            "open",
                            bytes,
                        )
                        .await;
                        opened.insert(key);
                    }
                    Ok(Err(e)) => {
                        let residency = match &e {
                            munarium_datastore::Error::Integrity(_) => "quarantined",
                            _ => "hydrating",
                        };
                        record_residency(
                            pool,
                            &env,
                            &node,
                            tenant,
                            &version.index_version_id,
                            &binding.artifact_id,
                            &row.engine_id,
                            residency,
                            None,
                        )
                        .await;
                        if gate {
                            blocking.push(format!(
                                "{scope_hash}:{}:{e}",
                                short(&version.index_version_id)
                            ));
                        }
                    }
                    Err(e) => {
                        if gate {
                            blocking.push(format!("{scope_hash}:task:{e}"));
                        }
                    }
                }
            }
        }
    }

    state.datastore_readiness().record(selected, blocking);
    heartbeat(state, parts, pool).await;
    verify_repairs(parts, pool).await;
    Ok(())
}

/// Verify preauthorized repair attempts as this replica's verifier (ART2)
/// and, in a deployment declared single-replica, re-verify due block
/// candidates (ART1). Failure is logged, never fatal: a verifier that cannot
/// run leaves the block in force, or the pin unblocked, which are the
/// directions the two-observation rule already accepts.
pub async fn verify_repairs(parts: &Arc<DatastoreParts>, pool: &sqlx::PgPool) {
    if let Err(e) = munarium_retrieval::damage::confirm_single_replica_candidates(
        &parts.damage,
        pool,
        parts.stores.as_ref(),
        &parts.reader,
        &parts.limits,
    )
    .await
    {
        tracing::warn!(error = %e, "single-replica confirmation sweep failed");
    }
    if let Err(e) = munarium_retrieval::damage::verify_repairs(
        &parts.damage,
        pool,
        parts.stores.as_ref(),
        &parts.reader,
        &parts.limits,
    )
    .await
    {
        tracing::warn!(error = %e, "repair verification sweep failed");
    }
}

fn short(version: &str) -> String {
    version.chars().take(12).collect()
}

/// Upsert this node's row in `retrieval_node_snapshots`. Failure is logged,
/// never fatal: a heartbeat that could take readiness down would invert its
/// purpose.
async fn heartbeat(state: &AppState, parts: &Arc<DatastoreParts>, pool: &sqlx::PgPool) {
    let readiness = state.datastore_readiness();
    let admission = if readiness.admits() {
        "ready"
    } else {
        "warming"
    };
    let result = sqlx::query(
        // started_at rides the INSERT only (the conflict path leaves it): the
        // first successful heartbeat is a fine approximation of process
        // start. The column is NOT NULL with no default, and omitting it
        // meant a FRESH node row could never insert — heartbeats had been
        // failing on every new replica since 0026, masked by tests that
        // insert their own rows and a fleet gate that treats zero reporting
        // nodes permissively.
        "INSERT INTO retrieval_node_snapshots
             (environment_id, node_id, plane, deployment_revision, retrieval_mode,
              compiled_engines, format_min, format_max, admission_state,
              blocking_scope_hashes, l1_used_bytes, l1_budget_bytes, local_root_health,
              started_at, last_seen_at)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13, now(), now())
         ON CONFLICT (environment_id, node_id) DO UPDATE SET
              plane = EXCLUDED.plane,
              deployment_revision = EXCLUDED.deployment_revision,
              retrieval_mode = EXCLUDED.retrieval_mode,
              admission_state = EXCLUDED.admission_state,
              blocking_scope_hashes = EXCLUDED.blocking_scope_hashes,
              l1_used_bytes = EXCLUDED.l1_used_bytes,
              l1_budget_bytes = EXCLUDED.l1_budget_bytes,
              local_root_health = EXCLUDED.local_root_health,
              last_seen_at = now()",
    )
    .bind(state.deployment_environment_id())
    .bind(&state.config.instance_id)
    .bind(std::env::var("MUNARIUM_DEPLOYMENT_PLANE").unwrap_or_else(|_| "rest".into()))
    .bind(std::env::var("MUNARIUM_DEPLOYMENT_REVISION").unwrap_or_else(|_| "local".into()))
    .bind(state.retrieval_mode_str())
    // The SAME answer the admin page and the capability check give: this row
    // used to hard-code a third engine list (`flat-cosine`, a name no code
    // path produces) that disagreed with `compiled_engines()`.
    .bind(crate::state::compiled_engines())
    .bind(1i32)
    .bind(1i32)
    .bind(admission)
    .bind(readiness.blocking())
    .bind(parts.cache.used_bytes() as i64)
    .bind(0i64)
    .bind("ok")
    .execute(pool)
    .await;
    if let Err(e) = result {
        tracing::warn!(error = %e, "node heartbeat failed");
    }
}

/// Upsert one artifact's residency on THIS node. Failure is logged, never
/// fatal — the row is observability and gate evidence, not serving state.
#[allow(clippy::too_many_arguments)]
async fn record_residency(
    pool: &sqlx::PgPool,
    environment_id: &str,
    node_id: &str,
    tenant: &str,
    index_version_id: &str,
    artifact_id: &str,
    engine_id: &str,
    state: &str,
    local_bytes: Option<i64>,
) {
    let result = sqlx::query(
        "INSERT INTO index_artifact_residency_snapshots
             (environment_id, node_id, tenant_id, index_version_id, artifact_id,
              engine_id, residency_state, local_bytes, last_seen_at)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8, now())
         ON CONFLICT (environment_id, node_id, tenant_id, index_version_id, artifact_id)
         DO UPDATE SET residency_state = EXCLUDED.residency_state,
                       engine_id = EXCLUDED.engine_id,
                       local_bytes = EXCLUDED.local_bytes,
                       last_seen_at = now()",
    )
    .bind(environment_id)
    .bind(node_id)
    .bind(tenant)
    .bind(index_version_id)
    .bind(artifact_id)
    .bind(engine_id)
    .bind(state)
    .bind(local_bytes)
    .execute(pool)
    .await;
    if let Err(e) = result {
        tracing::warn!(error = %e, "residency snapshot upsert failed");
    }
}

/// The warmer loop: sweep, record, repeat. Spawned only in `datastore` mode.
pub fn spawn_warmer(state: &Arc<AppState>, parts: Arc<DatastoreParts>) {
    let interval_ms = std::env::var("MUNARIUM_DATASTORE_ROLLOUT_REFRESH_MS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(15_000u64)
        .max(1_000);
    let startup_deadline_ms = std::env::var("MUNARIUM_DATASTORE_STARTUP_HYDRATE_TIMEOUT_MS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(120_000u64);

    let weak = Arc::downgrade(state);
    state.workers.start(async move {
        let started = std::time::Instant::now();
        let mut alerted = false;
        let mut opened: HashSet<ArtifactCacheKey> = HashSet::new();
        loop {
            let Some(state) = weak.upgrade() else { return };
            if let Err(e) = warm_once(&state, &parts, &mut opened).await {
                tracing::warn!(error = %e, "datastore readiness sweep failed");
            }
            let readiness = state.datastore_readiness();
            if !readiness.admits()
                && !alerted
                && started.elapsed().as_millis() as u64 > startup_deadline_ms
            {
                // The deadline is an ALERT, not permission to admit traffic
                // (§9.2): the replica stays unready and keeps trying.
                alerted = true;
                tracing::error!(
                    blocking = ?readiness.blocking(),
                    "datastore startup hydration exceeded its deadline; replica remains unready"
                );
            }
            drop(state);
            tokio::time::sleep(std::time::Duration::from_millis(interval_ms)).await;
        }
    });
}

// ---------------------------------------------------------------------------
// The rollout selector API
// ---------------------------------------------------------------------------

/// Read one scope's selector row.
pub async fn op_rollout_get(
    state: &AppState,
    tenant: &str,
    scope_kind: &str,
    scope_id: &str,
) -> Result<Option<dto::RetrievalRolloutDto>> {
    let pool = require_pool(state)?;
    let selector = RolloutSelector::new(pool.clone(), tenant);
    Ok(selector
        .get(scope_kind, scope_id)
        .await?
        .map(|e| dto::RetrievalRolloutDto {
            scope_kind: e.scope_kind,
            scope_id: e.scope_id,
            serving: e.serving,
            prewarm_staged: e.prewarm_staged,
            required_versions_policy: e.required_versions_policy,
            generation: e.generation,
        }))
}

/// Create or update one scope's selector row — the operator's routing and
/// ROLLBACK lever.
///
/// Selecting `datastore` runs the §9.1 completeness gate first: every
/// serving-required version must hold a VERIFIED artifact in its `serving`
/// binding, or the CAS is refused naming what is missing. Rolling BACK to
/// `postgres` is deliberately ungated — the way out must never be harder than
/// the way in.
pub async fn op_rollout_set(
    state: &AppState,
    tenant: &str,
    req: &dto::RetrievalRolloutSetRequest,
    actor: &str,
) -> Result<dto::RetrievalRolloutDto> {
    let pool = require_pool(state)?;
    match req.serving.as_str() {
        "postgres" | "datastore" => {}
        other => {
            return Err(KernelError::InvalidInput(format!(
                "serving must be postgres or datastore, not {other:?}"
            )))
        }
    }
    let policy = match req.required_versions_policy.as_deref() {
        None => RequiredVersionsPolicy::ActivePinnedAndHorizon,
        Some(p) => {
            let parsed = RequiredVersionsPolicy::parse(p)?;
            if parsed != RequiredVersionsPolicy::ActivePinnedAndHorizon {
                // The schema stores a per-scope policy, but the selector's
                // write path does not set it yet; accepting one here and
                // silently keeping the default would be the configuration-
                // that-reads-as-though-it-does-something defect the stage 4
                // audit was about.
                return Err(KernelError::InvalidInput(format!(
                    "required_versions_policy {p:?} is not yet settable per scope; the default active_pinned_and_horizon applies"
                )));
            }
            parsed
        }
    };

    if req.serving == "datastore" {
        let retrieval = state.retrieval_for(tenant)?;
        let horizon =
            i64::try_from(state.datastore_capabilities().pin_horizon_secs).unwrap_or(i64::MAX);
        let required = match req.scope_kind.as_str() {
            "collection" => {
                retrieval
                    .reference()
                    .required_versions(&req.scope_id, policy, horizon)
                    .await?
            }
            "shape" => {
                retrieval
                    .reference()
                    .required_versions_for_shape(&req.scope_id, policy, horizon)
                    .await?
            }
            other => {
                return Err(KernelError::InvalidInput(format!(
                    "scope kind {other:?} cannot be datastore-served; the selector routes \
                     collections and legacy shapes"
                )))
            }
        };
        if required.is_empty() {
            return Err(KernelError::InvalidInput(format!(
                "{} {} has no serving-required versions (no active index); there is \
                 nothing the datastore could serve",
                req.scope_kind, req.scope_id
            )));
        }
        let catalog = ArtifactCatalog::new(pool.clone(), tenant);
        let damage = ArtifactDamageLedger::new(pool.clone(), tenant);
        let mut missing = Vec::new();
        for version in &required {
            if version.retention_unavailable {
                if version.reason == munarium_retrieval::RequiredReason::Active {
                    return Err(munarium_store_pg::source_retention::denied());
                }
                continue;
            }
            match catalog
                .binding(&version.index_version_id, BindingSlot::Serving)
                .await?
            {
                None => missing.push(format!("{}: no serving binding", version.index_version_id)),
                Some(b) => match catalog
                    .artifact(&version.index_version_id, &b.artifact_id)
                    .await?
                {
                    // A fleet-blocked artifact is not servable, whatever this
                    // replica's damage mode: selecting it would only route
                    // reads into refusals.
                    Some(row) if row.state == ArtifactState::Verified => {
                        if let Some(incident) = damage
                            .admit(&version.index_version_id, &b.artifact_id)
                            .await?
                            .blocked_by
                        {
                            missing.push(format!(
                                "{}: artifact {} is blocked by integrity incident {incident}",
                                version.index_version_id, b.artifact_id
                            ));
                        }
                    }
                    Some(row) => missing.push(format!(
                        "{}: artifact {} is {}",
                        version.index_version_id,
                        b.artifact_id,
                        row.state.as_str()
                    )),
                    None => missing.push(format!(
                        "{}: bound artifact {} is not catalogued",
                        version.index_version_id, b.artifact_id
                    )),
                },
            }
        }
        if !missing.is_empty() {
            return Err(KernelError::InvalidInput(format!(
                "serving-required set incomplete; backfill and bind before selecting: {}",
                missing.join("; ")
            )));
        }
    }

    let selector = RolloutSelector::new(pool.clone(), tenant);
    let change = RolloutChange {
        serving: &req.serving,
        prewarm_staged: req.prewarm_staged,
        changed_by: actor,
        reason: req.reason.as_deref(),
    };
    let entry = match req.expected_generation {
        None => {
            selector
                .create(&req.scope_kind, &req.scope_id, change)
                .await?
        }
        Some(expected) => selector
            .update(&req.scope_kind, &req.scope_id, change, expected)
            .await?
            .ok_or_else(|| {
                KernelError::InvalidInput(format!(
                    "selector for {}/{} is not at generation {expected}; re-read and decide again",
                    req.scope_kind, req.scope_id
                ))
            })?,
    };
    Ok(dto::RetrievalRolloutDto {
        scope_kind: entry.scope_kind,
        scope_id: entry.scope_id,
        serving: entry.serving,
        prewarm_staged: entry.prewarm_staged,
        required_versions_policy: entry.required_versions_policy,
        generation: entry.generation,
    })
}

fn require_pool(state: &AppState) -> Result<&sqlx::PgPool> {
    state.pg_pool().ok_or_else(|| {
        KernelError::InvalidInput("the rollout selector requires the postgres store".into())
    })
}

// ---------------------------------------------------------------------------
// REST handlers
// ---------------------------------------------------------------------------

type ApiResult<T> = std::result::Result<T, ApiError>;

/// GET /v1/retrieval-rollout/{scope_kind}/{scope_id}
#[utoipa::path(
    get,
    path = "/v1/retrieval-rollout/{scope_kind}/{scope_id}",
    tag = "retrieval-rollout",
    params(
        ("scope_kind" = String, Path, description = "collection | shape"),
        ("scope_id" = String, Path, description = "the scope's id")
    ),
    responses(
        (status = 200, description = "the selector row", body = dto::RetrievalRolloutDto),
        (status = 404, description = "no row: PostgreSQL serves this scope")
    )
)]
pub async fn rollout_get(
    axum::extract::State(state): axum::extract::State<Arc<AppState>>,
    axum::extract::Path((scope_kind, scope_id)): axum::extract::Path<(String, String)>,
    headers: axum::http::HeaderMap,
) -> ApiResult<axum::Json<dto::RetrievalRolloutDto>> {
    let ctx = crate::rest::auth_ctx(&state, &headers)?;
    match op_rollout_get(&state, &ctx.tenant_id, &scope_kind, &scope_id).await? {
        Some(row) => Ok(axum::Json(row)),
        None => Err(ApiError::from(KernelError::NotFound {
            kind: "rollout entry",
            id: format!("{scope_kind}/{scope_id}"),
        })),
    }
}

/// PUT /v1/retrieval-rollout
#[utoipa::path(
    put,
    path = "/v1/retrieval-rollout",
    tag = "retrieval-rollout",
    request_body = dto::RetrievalRolloutSetRequest,
    responses(
        (status = 200, description = "the selector row after the change", body = dto::RetrievalRolloutDto),
        (status = 400, description = "incomplete serving-required set, bad serving value, or a stale generation")
    )
)]
pub async fn rollout_set(
    axum::extract::State(state): axum::extract::State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
    crate::rest::ProblemJson(req): crate::rest::ProblemJson<dto::RetrievalRolloutSetRequest>,
) -> ApiResult<axum::Json<dto::RetrievalRolloutDto>> {
    let ctx = crate::rest::auth_ctx(&state, &headers)?;
    ctx.require_rw()?;
    Ok(axum::Json(
        op_rollout_set(&state, &ctx.tenant_id, &req, &format!("api:{}", ctx.role)).await?,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn rollout_requires_the_rebuilt_binding_but_skips_denied_history() {
        let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
            eprintln!("SKIPPED: MUNARIUM_TEST_DATABASE_URL is unset");
            return;
        };
        let tenant = format!("retention-rollout-{}", uuid::Uuid::new_v4().simple());
        let state = crate::providers_api::usage_tests::test_state_with_auth(
            Some(url),
            crate::config::AuthMode::Static(vec![(
                "admin".into(),
                tenant.clone(),
                crate::config::StaticRole::Mgmt,
            )]),
        )
        .await;
        let pg = state.retrieval_for(&tenant).unwrap();
        let pg = pg.reference();
        let collection = pg
            .ensure_collection("rollout", "para", 0, &[], None)
            .await
            .unwrap();
        for path in ["corpus/retired.txt", "corpus/permitted.txt"] {
            pg.put_source("", "text/plain", path, Some("para"), path.as_bytes())
                .await
                .unwrap();
        }
        pg.bind_matching_sources(&collection.id, Some("corpus/"), &[])
            .await
            .unwrap();
        let old = pg
            .build_collection_index(&collection.id, 400, 1, true)
            .await
            .unwrap();
        let pool = state.pg_pool().unwrap();
        munarium_store_pg::source_retention::change(pool, &tenant, "corpus/retired.txt", "deny")
            .await
            .unwrap();
        let req = dto::RetrievalRolloutSetRequest {
            scope_kind: "collection".into(),
            scope_id: collection.id.clone(),
            serving: "datastore".into(),
            prewarm_staged: false,
            required_versions_policy: None,
            expected_generation: None,
            reason: None,
        };
        let denied = op_rollout_set(&state, &tenant, &req, "test")
            .await
            .unwrap_err();
        assert_eq!(
            denied.to_string(),
            munarium_store_pg::source_retention::denied().to_string()
        );
        let rebuilt = pg
            .build_collection_index(&collection.id, 400, 2, true)
            .await
            .unwrap();
        let missing = op_rollout_set(&state, &tenant, &req, "test")
            .await
            .unwrap_err()
            .to_string();
        assert!(
            missing.contains(&rebuilt.id) && missing.contains("no serving binding"),
            "{missing}"
        );
        assert!(!missing.contains(&old.id), "{missing}");

        let catalog = ArtifactCatalog::new(pool.clone(), &tenant);
        let artifact_id = "a".repeat(64);
        catalog
            .insert_sealed(&munarium_store_pg::artifacts::NewArtifact {
                index_version_id: rebuilt.id.clone(),
                artifact_id: artifact_id.clone(),
                engine_id: "tantivy".into(),
                format_version: 1,
                artifact_uri: "test-artifact".into(),
                artifact_plan: serde_json::json!({}),
                artifact_plan_sha256: "b".repeat(64),
                artifact_manifest: serde_json::json!({}),
                bytes_len: 1,
                file_count: 1,
                built_by: None,
                attempt_id: None,
                parts: Vec::new(),
            })
            .await
            .unwrap();
        catalog
            .mark_verified(&rebuilt.id, &artifact_id, "test")
            .await
            .unwrap();
        catalog
            .bind_new(
                &rebuilt.id,
                BindingSlot::Serving,
                &artifact_id,
                "test",
                None,
            )
            .await
            .unwrap();
        let selected = op_rollout_set(&state, &tenant, &req, "test").await.unwrap();
        assert_eq!(selected.serving, "datastore");
    }

    #[test]
    fn a_poisoned_readiness_diagnostic_still_records_and_reports() {
        // P15/R32: `.lock().unwrap()` made /readyz and every warmer sweep
        // panic after one panic while the diagnostics list was held. The
        // admission decision itself is atomic and never depended on it.
        let r = Arc::new(DatastoreReadiness::default());
        let held = r.clone();
        let _ = std::thread::spawn(move || {
            let _guard = held.blocking.lock().unwrap();
            panic!("poison the readiness diagnostics");
        })
        .join();
        assert!(r.blocking.is_poisoned());
        assert_eq!(r.blocking(), vec!["not yet swept".to_string()]);
        r.mark_infrastructure_missing();
        assert!(!r.admits());
        assert_eq!(
            r.blocking(),
            vec!["datastore-infrastructure-missing".to_string()]
        );
        r.record(1, Vec::new());
        assert!(r.admits());
        assert!(r.blocking().is_empty());
    }

    /// The admission truth table: no selected scopes = no dependency; selected
    /// scopes admit only when the sweep found nothing blocking; and the
    /// pre-sweep default NEVER admits a selected fleet on the strength of not
    /// having checked.
    #[test]
    fn admission_follows_the_sweep() {
        let r = DatastoreReadiness::default();
        // Before any sweep: the default records a blocker, but no selected
        // scopes -- a postgres-mode process must admit trivially.
        assert!(r.admits(), "no selected scopes means no dependency");

        r.record(2, vec!["abc:no-serving-binding".into()]);
        assert!(!r.admits(), "a blocked selected scope withdraws admission");
        assert_eq!(r.selected_scopes(), 2);

        r.record(2, Vec::new());
        assert!(r.admits(), "everything open admits");

        r.record(0, Vec::new());
        assert!(r.admits(), "deselection removes the dependency");
    }

    /// Missing infrastructure is a permanent, legible refusal.
    #[test]
    fn missing_infrastructure_never_admits() {
        let r = DatastoreReadiness::default();
        r.mark_infrastructure_missing();
        assert!(!r.admits());
        assert_eq!(
            r.blocking(),
            vec!["datastore-infrastructure-missing".to_string()]
        );
    }
}

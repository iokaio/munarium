// SPDX-License-Identifier: Apache-2.0
//! Datastore serving, server side: the shared infrastructure parts,
//! the readiness warmer, the rollout selector API, and promotion.
//!
//! The §9.2 contract this file exists to keep: **a replica with any
//! datastore-selected scope is not ready until its complete serving-required
//! set is hydrated, verified and openable** — and a replica with none has no
//! datastore readiness dependency at all. Warming is asynchronous and
//! bounded; the readiness probe reads maintained state and performs no I/O.

use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex};

use munarium_core::{KernelError, Result};
use munarium_datastore::hydrate::{CacheBudget, L1Cache, Residency};
use munarium_datastore::verify::{Limits, ReaderCapabilities};
use munarium_datastore::ArtifactCacheKey;
use munarium_retrieval::damage::{DamageContext, DamageGuard, DamageMode, FailureSite};
use munarium_retrieval::executor::{open_places, ArtifactExecutor, L0Cache, OpenFailure};
use munarium_retrieval::groups::{IndexLists, Share};
use munarium_retrieval::holders::{HeldIndexes, IndexHolders, NamedArtifact};
use munarium_retrieval::mirror::ArtifactStoreFactory;
use munarium_retrieval::serving::ServingPlane;
use munarium_retrieval::{Activation, RequiredVersionsPolicy, Retrieval, Scope};
use munarium_store_pg::artifact_damage::ArtifactDamageLedger;
use munarium_store_pg::artifacts::{ArtifactCatalog, ArtifactState, BindingSlot};
use munarium_store_pg::rollout::{RolloutChange, RolloutSelector};
use munarium_store_pg::search_servers;

use crate::datastore_builds::tenant_path_hash;
use crate::error::ApiError;
use crate::search_servers::{Role, SearchServers};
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
    /// The search Servers that hold the indexes. `None`: this process opens
    /// them itself.
    pub holders: Option<Arc<dyn IndexHolders>>,
    /// The parts of each index that this process holds. `None`: all.
    pub share: Option<Share>,
    /// The lists of the indexes that it holds in part.
    pub lists: Arc<IndexLists>,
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

/// Local artifacts that nobody needed for this time are removed.
const QUIET: std::time::Duration = std::time::Duration::from_secs(60 * 60);

impl DatastoreParts {
    fn local_cache() -> std::result::Result<L1Cache, String> {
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
        L1Cache::new(std::path::Path::new(&local_root).join("l1"), budget)
            .map_err(|e| e.to_string())
    }

    /// Build the parts, or say exactly why there are none. Shared by shadow
    /// and serving arming; the mode gate is the CALLER's, because which modes
    /// need parts is the caller's contract.
    pub fn build(
        config: &crate::config::Config,
        index_memory: u64,
        role: &Role,
    ) -> std::result::Result<Arc<Self>, String> {
        let (cache, holders) = match role {
            Role::Serving(calls) => {
                let servers: Arc<dyn IndexHolders> = Arc::new(SearchServers::new(calls.clone()));
                (L1Cache::elsewhere(), Some(servers))
            }
            Role::Combined | Role::Search(_) => (Self::local_cache()?, None),
        };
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
            holders,
            role.share(),
        ))
    }

    /// Take the local directory for this process, keep the artifacts that an
    /// earlier one left there, and remove later what nobody asked for.
    pub(crate) fn take_local_directory(
        &self,
        workers: &crate::lifecycle::Workers,
    ) -> std::result::Result<(), munarium_datastore::Error> {
        if self.cache.root().is_none() {
            return Ok(());
        }
        let removed = self.cache.reconcile_startup()?;
        let found = self.cache.disk_reuse().waiting;
        if found + removed > 0 {
            tracing::info!(
                found,
                bytes = self.cache.used_bytes(),
                removed,
                "local datastore artifacts of an earlier run; each is checked before its first use"
            );
        }
        if found == 0 {
            return Ok(());
        }
        let cache = Arc::clone(&self.cache);
        workers.start(async move {
            loop {
                tokio::time::sleep(QUIET / 6).await;
                let cache = Arc::clone(&cache);
                let discard = move || cache.discard_unchecked(QUIET);
                match tokio::task::spawn_blocking(discard).await {
                    Ok(Ok(left)) if left.waiting > 0 => {}
                    Ok(Ok(done)) if done.rejected > 0 => {
                        tracing::warn!(
                            reused = done.reused,
                            rejected = done.rejected,
                            "local datastore artifacts differed from their manifest or could not \
                             be read, and were fetched again; check the local disk"
                        );
                        return;
                    }
                    Ok(Ok(done)) => {
                        tracing::info!(reused = done.reused, "local datastore artifacts settled");
                        return;
                    }
                    Ok(Err(error)) => {
                        tracing::warn!(%error, "removing unused local datastore artifacts failed");
                    }
                    Err(_) => return,
                }
            }
        });
        Ok(())
    }

    /// Assemble parts from already-built pieces. `build` uses it after
    /// reading the environment; tests use it to stand up several replicas'
    /// parts over one database without process-global configuration.
    pub fn from_parts(
        cache: Arc<L1Cache>,
        stores: Arc<dyn ArtifactStoreFactory>,
        l0: L0Cache,
        damage: Arc<DamageGuard>,
        holders: Option<Arc<dyn IndexHolders>>,
        share: Option<Share>,
    ) -> Arc<Self> {
        Arc::new(Self {
            cache,
            l0: Arc::new(l0),
            stores,
            reader: ReaderCapabilities::v1(),
            limits: Limits::default(),
            damage,
            holders,
            share,
            lists: Arc::default(),
        })
    }

    /// The indexes of this process, for searches of other Servers.
    pub(crate) fn held(&self) -> Arc<HeldIndexes> {
        Arc::new(HeldIndexes {
            cache: Arc::clone(&self.cache),
            l0: Arc::clone(&self.l0),
            reader: self.reader.clone(),
            limits: self.limits,
            share: self.share.clone(),
            lists: Arc::clone(&self.lists),
        })
    }

    /// The artifacts of an index that this process holds, by their places: one
    /// entry for each different share.
    fn places(&self, artifacts: &[NamedArtifact]) -> Vec<Vec<usize>> {
        match &self.share {
            None => vec![(0..artifacts.len()).collect()],
            Some(share) => share.of(artifacts),
        }
    }

    /// What this process holds of an index, whether or not it opens.
    fn own(&self, tenant: &str, target: &warmer::Target) -> Vec<ArtifactCacheKey> {
        let pins = target.sources.iter().map(|source| &source.pin);
        let artifacts: Vec<_> = pins
            .map(|pin| NamedArtifact {
                index_version_id: pin.index_version_id.clone(),
                artifact_id: pin.artifact_id.clone(),
            })
            .collect();
        let domain = tenant_path_hash(tenant);
        let places = self.places(&artifacts).into_iter().flatten();
        let own = places.filter_map(|at| artifacts.get(at)).map(|a| {
            let (version, artifact) = (a.index_version_id.clone(), a.artifact_id.clone());
            ArtifactCacheKey::new(domain.clone(), version, artifact)
        });
        own.collect()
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
            holders: self.holders.clone(),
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

const SEARCH_WAIT: &str = "waiting for an answer of the search Servers";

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
            // Only a serving replica starts a warmer and needs its verdict.
            ready: AtomicBool::new(true),
            selected_scopes: AtomicI64::new(0),
            blocking: Mutex::new(vec!["not yet swept".into()]),
        }
    }
}

impl DatastoreReadiness {
    /// Close admission synchronously, before the first sweep can be scheduled.
    /// A failed set read leaves this initial verdict in place.
    pub(crate) fn begin_warming(&self) {
        self.ready.store(false, Ordering::Release);
    }

    pub fn admits(&self) -> bool {
        self.ready.load(Ordering::Acquire)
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

    /// This process opens no index, so none can keep it from serving.
    pub(crate) fn mark_held_elsewhere(&self) {
        self.record(0, Vec::new());
    }

    /// A Server that holds no index and starts is not ready before the search
    /// Servers of `groups` have answered it.
    pub(crate) fn wait_for_search_servers(&self, groups: &str) {
        let why = match groups {
            "" => SEARCH_WAIT.to_owned(),
            groups => format!("{SEARCH_WAIT}: {groups}"),
        };
        self.record(0, vec![why]);
    }

    pub(crate) fn end_search_wait(&self) {
        self.record(0, Vec::new());
    }

    /// What `/readyz` names while this Server waits for search Servers.
    pub(crate) fn search_wait(&self) -> Option<String> {
        let first = self.blocking_list().first().cloned();
        first.filter(|why| !self.admits() && why.starts_with(SEARCH_WAIT))
    }

    fn record(&self, selected: i64, blocking: Vec<String>) {
        self.selected_scopes.store(selected, Ordering::Relaxed);
        let ready = blocking.is_empty();
        *self.blocking_list() = blocking;
        self.ready.store(ready, Ordering::Release);
    }
}

use munarium_retrieval::executor::ArtifactSource;
use munarium_store_pg::warmer::{self, Heartbeat, Observation};
use std::collections::HashMap;

type Observations = HashMap<ArtifactCacheKey, Observation>;

pub(crate) struct Warmer {
    boot: uuid::Uuid,
    // Evidence of a successful probe, independent of L0 eviction. Check
    // membership and the local residency of every part again on each pass.
    opened: HashMap<ArtifactCacheKey, Vec<ArtifactCacheKey>>,
    published: Option<Observations>,
    completed: bool,
    /// What did not open since the last complete look at all indexes.
    failed: HashMap<ArtifactCacheKey, String>,
    /// After this time a pass starts no other index.
    pub(crate) turn: std::time::Duration,
}

impl Default for Warmer {
    fn default() -> Self {
        Self {
            boot: uuid::Uuid::new_v4(),
            opened: HashMap::new(),
            published: None,
            completed: false,
            failed: HashMap::new(),
            turn: refresh_interval(),
        }
    }
}

struct Pending {
    /// A version waits for it.
    waiting: bool,
    sources: Arc<Vec<ArtifactSource>>,
    places: Vec<Vec<usize>>,
    /// The artifacts at these places, each once.
    members: Vec<ArtifactCacheKey>,
    observation: Observation,
    gate: Option<String>,
    residency: Residency,
}

fn resident_bytes<'a>(
    parts: &DatastoreParts,
    mut keys: impl Iterator<Item = &'a ArtifactCacheKey>,
) -> Option<i64> {
    keys.try_fold(0i64, |bytes, key| {
        if parts.cache.is_quarantined(key) {
            return None;
        }
        bytes.checked_add(i64::try_from(parts.cache.resident(key)?.bytes).ok()?)
    })
}

impl Warmer {
    async fn publish(
        &mut self,
        state: &AppState,
        parts: &DatastoreParts,
        pool: &sqlx::PgPool,
        observations: &Observations,
    ) {
        let readiness = state.datastore_readiness();
        let zone = crate::search_servers::zone();
        let (group, lists) = state.server_role().membership().unzip();
        let count = |bytes: u64| i64::try_from(bytes).unwrap_or(i64::MAX);
        let free = parts.cache.root().and_then(|root| {
            let free = munarium_retrieval::direct::free_bytes(root);
            free.inspect_err(|e| tracing::warn!(error = %e, "the free disk was not read"))
                .ok()
        });
        let heartbeat = Heartbeat {
            environment: &state.deployment_environment_id(),
            node: &state.config.instance_id,
            role: state.server_role().as_str(),
            zone: zone.as_deref(),
            plane: std::env::var("MUNARIUM_DEPLOYMENT_PLANE").unwrap_or_else(|_| "rest".into()),
            revision: std::env::var("MUNARIUM_DEPLOYMENT_REVISION")
                .unwrap_or_else(|_| "local".into()),
            mode: state.retrieval_mode_str(),
            engines: crate::state::compiled_engines(),
            admission: if readiness.admits() {
                "ready"
            } else {
                "warming"
            },
            blocking: readiness.blocking(),
            used: count(parts.cache.used_bytes()),
            largest: parts.cache.largest_bytes().map(count),
            free: free.map(count),
            group,
            lists: lists.unwrap_or_default(),
            boot: self.boot,
            stale_after: crate::storage_api::STALE_AFTER_SECS as f64,
        };
        let changed = (self.published.as_ref() != Some(observations))
            .then(|| observations.values().cloned().collect::<Vec<_>>());
        match heartbeat.publish(pool, changed.as_deref()).await {
            Ok(()) if changed.is_some() => self.published = Some(observations.clone()),
            Ok(()) => {}
            Err(e) => {
                // An ambiguous commit must resend the complete set next time.
                self.published = None;
                tracing::warn!(error = %e, "node residency publication failed");
            }
        }
    }
}

/// Load the complete serving set in one snapshot, then check this replica's
/// local state. A prewarm failure never blocks admission. `true`: some of it was
/// not looked at yet, so do the next pass at once.
pub(crate) async fn warm_once(
    state: &AppState,
    parts: &Arc<DatastoreParts>,
    warmer: &mut Warmer,
) -> Result<bool> {
    let pool = state.pg_pool().ok_or_else(|| {
        KernelError::InvalidInput("datastore readiness requires the postgres store".into())
    })?;
    let horizon =
        i64::try_from(state.datastore_capabilities().pin_horizon_secs).unwrap_or(i64::MAX);
    let scopes = warmer::scopes(pool, horizon).await?;
    let mut selected = 0;
    let mut blocking = Vec::new();
    let mut observations = Observations::new();
    let mut pending = Vec::new();
    let mut proven = HashMap::new();
    let mut heads = std::collections::HashSet::new();
    // Also what does not open now: searches can still use the rest of it.
    let mut needed_here = std::collections::HashSet::new();
    for scope in scopes {
        let tenant = &scope.tenant;
        let scope_hash = {
            use sha2::Digest as _;
            let d =
                sha2::Sha256::digest(format!("{tenant}/{}/{}", scope.kind, scope.id).as_bytes());
            hex::encode(d)[..12].to_string()
        };
        needed_here.extend(scope.targets.iter().flat_map(|t| parts.own(tenant, t)));
        selected += i64::from(scope.selected);
        let Ok(policy) = RequiredVersionsPolicy::parse(&scope.policy) else {
            if scope.selected {
                blocking.push(format!("{scope_hash}:unsupported-required-versions-policy"));
            }
            continue;
        };
        if !matches!(scope.kind.as_str(), "collection" | "shape") {
            if scope.selected {
                blocking.push(format!(
                    "{scope_hash}:unsupported-scope-kind-{}",
                    scope.kind
                ));
            }
            continue;
        }
        if policy == RequiredVersionsPolicy::ActiveAndPinned
            || (policy == RequiredVersionsPolicy::ActivePinnedAndHorizon && horizon <= 0)
        {
            if scope.selected {
                blocking.push(format!(
                    "{scope_hash}:required-versions:invalid pin horizon or policy"
                ));
            }
            continue;
        }
        let damage = parts.damage_context(pool, tenant);
        for target in scope.targets {
            // A version that waits for search Servers answers nobody yet.
            let needed = target.serving && !target.waiting;
            let gate = scope.selected && needed;
            let version = &target.version;
            let Some(head) = target.sources.first() else {
                if gate {
                    blocking.push(format!(
                        "{scope_hash}:{}:no-serving-binding",
                        short(version)
                    ));
                }
                continue;
            };
            if target.sources.iter().any(|s| s.state != "verified") {
                if gate {
                    blocking.push(format!(
                        "{scope_hash}:{}:artifact-not-verified",
                        short(version)
                    ));
                }
                continue;
            }
            let sources = target
                .sources
                .iter()
                .map(|s| {
                    let pin = &s.pin;
                    Ok(ArtifactSource {
                        index_version_id: pin.index_version_id.clone(),
                        artifact_id: pin.artifact_id.clone(),
                        key: ArtifactCacheKey::new(
                            tenant_path_hash(tenant),
                            pin.index_version_id.clone(),
                            pin.artifact_id.clone(),
                        ),
                        store: parts.stores.store_for_prefix(&s.uri)?,
                    })
                })
                .collect::<Result<Vec<_>>>();
            let sources = match sources {
                Ok(s) => s,
                Err(e) => {
                    if gate {
                        blocking.push(format!("{scope_hash}:store: {e}"));
                    }
                    continue;
                }
            };
            let key = sources[0].key.clone();
            heads.insert(key.clone());
            let mut observation = Observation {
                tenant: tenant.clone(),
                version: version.clone(),
                artifact: key.artifact_id.clone(),
                engine: head.engine.clone(),
                state: "open",
                bytes: None,
            };
            if let Some(damage) = &damage {
                for (source, row) in sources.iter().zip(&target.sources) {
                    damage.apply_clearance(&source.key, &row.pin, &parts.cache, &parts.l0);
                }
                // A fleet block refuses this pin on every node. Retain the
                // existing readiness rule for unrelated scopes.
                if target.sources.iter().any(|s| s.pin.blocked_by.is_some()) {
                    observation.state = "blocked";
                    observations.insert(key, observation);
                    continue;
                }
            }
            let named: Vec<_> = sources.iter().map(ArtifactSource::named).collect();
            let places = parts.places(&named);
            let own: std::collections::BTreeSet<_> = places.iter().flatten().collect();
            let members: Vec<_> = own.into_iter().map(|at| sources[*at].key.clone()).collect();
            if warmer.opened.get(&key) == Some(&members) {
                if let Some(bytes) = resident_bytes(parts, members.iter()) {
                    observation.bytes = Some(bytes);
                    observations.insert(key.clone(), observation);
                    proven.insert(key, members);
                    continue;
                }
            }
            pending.push(Pending {
                waiting: target.waiting,
                sources: Arc::new(sources),
                places,
                members,
                observation,
                gate: gate.then(|| format!("{scope_hash}:{}", short(version))),
                residency: if needed {
                    Residency::ServingRequired
                } else {
                    Residency::StagedPrewarm
                },
            });
        }
    }
    parts.lists.keep(&heads);
    // A new version waits for every search Server, also for one that fetches
    // indexes for hours. So its parts come first, and what remains is looked at
    // again after a while. What failed comes last, or it could hold up the rest.
    pending.sort_by_key(|p| (warmer.failed.contains_key(&p.sources[0].key), !p.waiting));
    let started = std::time::Instant::now();
    let mut left = false;
    if !pending.is_empty() {
        // A single slow hydration must not carry a missing artifact forward
        // as open, or age out the rest of the fleet's promotion evidence.
        // After startup keep the last completed readiness verdict during
        // hydration. Otherwise simultaneous refreshes drain the entire fleet.
        if !warmer.completed {
            let mut before = blocking.clone();
            before.extend(
                pending
                    .iter()
                    .filter_map(|p| p.gate.as_ref().map(|g| format!("{g}:hydrating"))),
            );
            state.datastore_readiness().record(selected, before);
        }
        for p in &pending {
            let key = &p.sources[0].key;
            let mut waiting = p.observation.clone();
            waiting.state = warmer
                .published
                .as_ref()
                .and_then(|last| last.get(key))
                .filter(|old| old.state == "quarantined")
                .map_or("hydrating", |old| old.state);
            observations.insert(key.clone(), waiting);
        }
        warmer.publish(state, parts, pool, &observations).await;
    }
    for Pending {
        sources,
        places,
        members,
        mut observation,
        gate,
        residency,
        ..
    } in pending
    {
        if started.elapsed() > warmer.turn {
            let failed = warmer.failed.get(&sources[0].key);
            left |= failed.is_none();
            let why = failed.map_or("hydrating", String::as_str);
            blocking.extend(gate.map(|g| format!("{g}:{why}")));
            continue;
        }
        let key = sources[0].key.clone();
        let damage = parts.damage_context(pool, &observation.tenant);
        let cache = Arc::clone(&parts.cache);
        let reader = parts.reader.clone();
        let limits = parts.limits;
        let quarantined: Vec<bool> = sources
            .iter()
            .map(|source| parts.cache.is_quarantined(&source.key))
            .collect();
        let to_open = Arc::clone(&sources);
        let probe = parts.l0.probe();
        let lists = Arc::clone(&parts.lists);
        let outcome = tokio::task::spawn_blocking(move || {
            // Openable is part of the admission bar (§9.2): hydrated
            // bytes that cannot open are not capacity.
            places.iter().try_for_each(|places| {
                let sources = to_open.as_slice();
                open_places(
                    &cache, &probe, &lists, sources, places, &reader, &limits, residency,
                )
                .map(|_| ())
            })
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
                observation.bytes = resident_bytes(parts, members.iter());
                if observation.bytes.is_some() {
                    proven.insert(key.clone(), members);
                    observations.insert(key, observation);
                } else if let Some(g) = gate {
                    blocking.push(format!("{g}:not-resident"));
                }
            }
            Ok(Err(e)) => {
                warmer.failed.insert(key.clone(), e.to_string());
                observation.state = match &e {
                    munarium_datastore::Error::Integrity(_) => "quarantined",
                    _ => "hydrating",
                };
                observations.insert(key, observation);
                if let Some(g) = gate {
                    blocking.push(format!("{g}:{e}"));
                }
            }
            Err(e) => {
                if let Some(g) = gate {
                    blocking.push(format!("{g}:task:{e}"));
                }
            }
        }
    }

    // Opening a new artifact may have evicted a previously observed part.
    // Never extend that proof to the final confirmation.
    proven.retain(|key, members| {
        let Some(bytes) = resident_bytes(parts, members.iter()) else {
            observations.remove(key);
            return false;
        };
        if let Some(open) = observations.get_mut(key) {
            open.bytes = Some(bytes);
        }
        true
    });
    if !left {
        warmer.failed.clear();
        if parts.share.is_some() || matches!(state.server_role(), Role::Search(_)) {
            for key in parts.cache.need_only(&needed_here, QUIET) {
                parts.l0.remove(&key);
                if let Err(error) = parts.cache.evict_unused(&key, QUIET) {
                    tracing::warn!(artifact = %key, %error, "an unused local artifact stays");
                }
            }
        }
    }
    warmer.opened = proven;
    // The verdict of the last complete pass holds until the next one.
    if !(left && warmer.completed) {
        state.datastore_readiness().record(selected, blocking);
    }
    warmer.completed |= !left;
    warmer.publish(state, parts, pool, &observations).await;
    verify_repairs(parts, pool).await;
    Ok(left)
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

/// The error stays until someone changes the version or its sources.
fn lasts(error: &KernelError) -> bool {
    !matches!(
        error,
        KernelError::Storage(_)
            | KernelError::DatastoreUnavailable(_)
            | KernelError::Overloaded(_)
            | KernelError::RateLimited(_)
            | KernelError::HeadConflict { .. }
    )
}

/// Activate the versions that every live search Server has open now, and give
/// up those that can no longer become active.
pub(crate) async fn activate_waiting(
    pool: &sqlx::PgPool,
    gate: &search_servers::Gate,
    retrieval: impl Fn(&str) -> Result<Retrieval>,
) -> Result<()> {
    for wait in gate.waits(pool).await? {
        let scope = match wait.scope_kind.as_str() {
            "collection" => Scope::Collection(&wait.scope_id),
            _ => Scope::Shape(&wait.scope_id),
        };
        let servable = retrieval(&wait.tenant)?
            .servable(scope, &wait.version)
            .await;
        if let Some(error) = servable.err().filter(lasts) {
            tracing::warn!(%error, version = %wait.version, scope = %wait.scope_id, "a version no longer waits: it cannot become active");
            search_servers::give_up(pool, &wait, &error.to_string()).await?;
        }
    }
    for search_servers::Ready { wait, listed, live } in gate.ready(pool).await? {
        let retrieval = retrieval(&wait.tenant)?;
        let expected = wait.expected_active.as_deref();
        let mut tx = pool
            .begin()
            .await
            .map_err(|e| KernelError::Storage(e.to_string()))?;
        let result = if wait.scope_kind == "collection" {
            retrieval
                .activate_collection_index_cas_in(&mut tx, &wait.scope_id, &wait.version, expected)
                .await
        } else {
            retrieval
                .activate_index_cas_in(&mut tx, &wait.scope_id, &wait.version, expected)
                .await
        };
        match result {
            Ok(Activation::Active) => {
                tracing::info!(version = %wait.version, scope = %wait.scope_id, "a version that waited for the search Servers is active");
                if live < i64::from(listed) {
                    tracing::warn!(version = %wait.version, live, listed, "a version became active while search Servers are missing");
                }
            }
            // A new wait for the same version can have replaced this one.
            Ok(Activation::Waits) => {}
            Ok(Activation::Changed) => {
                tracing::info!(version = %wait.version, scope = %wait.scope_id, "a version no longer waits: another one became active");
                search_servers::forget(&mut *tx, &wait).await?;
            }
            Err(e) => {
                tracing::warn!(error = %e, version = %wait.version, "a version that waited did not become active");
                continue;
            }
        }
        tx.commit()
            .await
            .map_err(|e| KernelError::Storage(e.to_string()))?;
    }
    Ok(())
}

fn short(version: &str) -> String {
    version.chars().take(12).collect()
}

/// How often a process looks for changes of the serving set.
pub(crate) fn refresh_interval() -> std::time::Duration {
    let set = std::env::var("MUNARIUM_DATASTORE_ROLLOUT_REFRESH_MS").ok();
    let ms = set.and_then(|v| v.parse().ok()).unwrap_or(15_000u64);
    std::time::Duration::from_millis(ms.max(1_000))
}

/// The warmer loop: sweep, record, repeat. Spawned only in `datastore` mode.
pub fn spawn_warmer(state: &Arc<AppState>, parts: Arc<DatastoreParts>) {
    state.datastore_readiness().begin_warming();
    let startup_deadline_ms = std::env::var("MUNARIUM_DATASTORE_STARTUP_HYDRATE_TIMEOUT_MS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(120_000u64);

    let weak = Arc::downgrade(state);
    state.workers.start(async move {
        let started = std::time::Instant::now();
        let mut alerted = false;
        let mut warmer = Warmer::default();
        loop {
            let Some(state) = weak.upgrade() else { return };
            let left = warm_once(&state, &parts, &mut warmer).await;
            let left = left.unwrap_or_else(|e| {
                tracing::warn!(error = %e, "datastore readiness sweep failed");
                false
            });
            if let (Role::Search(_), Some(pool)) = (state.server_role(), state.pg_pool()) {
                let gate = state.server_role().gate(state.deployment_environment_id());
                let retrieval = |tenant: &str| state.retrieval_for(tenant);
                if let Err(e) = activate_waiting(pool, &gate, retrieval).await {
                    tracing::warn!(error = %e, "versions that wait for the search Servers were not read");
                }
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
            if !left {
                tokio::time::sleep(refresh_interval()).await;
            }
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
    crate::postgres_only::ROLLOUT.pool(state)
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

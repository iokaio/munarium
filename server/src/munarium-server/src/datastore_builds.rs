// SPDX-License-Identifier: Apache-2.0
//! The server's side of mirror builds: where artifacts live, who counts the
//! cost, and the tenant-scoped operations an operator can ask for.
//!
//! The coordinator ([`munarium_retrieval::mirror`]) knows how to build an
//! artifact and in what order to publish it. It deliberately knows nothing
//! about Azure, about this process's metrics format, or about which tenant is
//! asking. That is what this module supplies.
//!
//! ## Nothing here accepts an artifact hash as authority
//!
//! Every operation is reached through an authorized tenant and names a logical
//! version. An `artifact_id` appears only as an ANSWER — never as a parameter
//! that grants access to open, inspect, rebuild or delete something. A content
//! hash is a statement about bytes, and two tenants holding identical corpora
//! legitimately hold identical hashes.

use std::sync::Arc;

use munarium_core::{KernelError, Result};
use munarium_datastore::shard::OpenShard;
use munarium_datastore::store::ArtifactStore;
use munarium_datastore::verify::{Limits, ReaderCapabilities};
use munarium_retrieval::backfill::BackfillOutcome;
use munarium_retrieval::build_metrics::{
    BuildMetrics, BuildObserver, IndexBuildMetrics, IndexBuildObserver,
};
use munarium_retrieval::mirror::{
    ArtifactStoreFactory, LocalStoreFactory, MirrorContext, MirrorOutcome,
};
use munarium_retrieval::{Activation, RequiredVersionsPolicy};
use munarium_store_pg::artifacts::{ArtifactCatalog, ArtifactState, BindingSlot};
use munarium_store_pg::attempts::BuildAttempts;
use munarium_store_pg::jobs::{JobFence, JobSignal};
use munarium_store_pg::storage_report::{self, Fleet};

use munarium_api_types as dto;

use crate::error::ApiError;
use crate::state::AppState;

pub(crate) fn staging_root() -> Result<std::path::PathBuf> {
    std::env::var("MUNARIUM_DATASTORE_STAGING_ROOT")
        .or_else(|_| {
            std::env::var("MUNARIUM_DATASTORE_LOCAL_ROOT")
                .map(|r| format!("{}/staging", r.trim_end_matches(['/', '\\'])))
        })
        .map(std::path::PathBuf::from)
        .map_err(|_| {
            KernelError::InvalidInput(
                "a mirror build needs MUNARIUM_DATASTORE_STAGING_ROOT (or \
                 MUNARIUM_DATASTORE_LOCAL_ROOT, under which a staging/ directory is used): \
                 content is sealed locally before it is published"
                    .into(),
            )
        })
}

pub(crate) async fn reclaim_direct_spools_at_startup() -> Result<usize> {
    munarium_retrieval::direct::reclaim_direct_spools(staging_root()?).await
}

/// Records build cost into the process metrics.
///
/// Labels are `mode`, `outcome` and `phase` only. No tenant, collection,
/// version, artifact id or path appears, per §13.1 — a per-tenant series here
/// would multiply cardinality by the tenant count and leak the tenant list to
/// anyone who can scrape.
pub struct MetricsObserver {
    metrics: Arc<crate::metrics::Metrics>,
}

impl std::fmt::Debug for MetricsObserver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The registry holds every recorded series; printing it would put the
        // whole exposition into a log line.
        f.write_str("MetricsObserver")
    }
}

impl MetricsObserver {
    pub fn new(metrics: Arc<crate::metrics::Metrics>) -> Self {
        Self { metrics }
    }
}

impl BuildObserver for MetricsObserver {
    fn build_finished(&self, m: &BuildMetrics) {
        let base = crate::metrics::labels(&[("mode", m.mode), ("outcome", m.outcome)]);
        self.metrics.inc("munarium_index_build_total", base.clone());
        if m.chunks > 0 {
            self.metrics
                .inc_by("munarium_index_build_chunks_total", base.clone(), m.chunks);
        }
        if m.bytes > 0 {
            self.metrics
                .inc_by("munarium_index_build_bytes_total", base, m.bytes);
        }
        for (phase, seconds) in [
            ("export", m.export_seconds),
            ("seal", m.seal_seconds),
            ("publish", m.publish_seconds),
            ("total", m.total_seconds),
        ] {
            self.metrics.observe(
                "munarium_index_build_duration_seconds",
                crate::metrics::labels(&[("mode", m.mode), ("phase", phase)]),
                seconds,
            );
        }
    }

    fn index_build_finished(&self, metrics: &IndexBuildMetrics) {
        if self.metrics.index_build_enabled() {
            self.metrics.index_build_finished(metrics);
        }
    }

    fn publication_blocked(&self, mode: &'static str, refused: bool) {
        self.metrics.inc(
            "munarium_artifact_publication_blocked_total",
            crate::metrics::labels(&[
                ("mode", mode),
                ("action", if refused { "refused" } else { "published" }),
            ]),
        );
    }
}

/// An artifact store factory over a cloud object client.
///
/// Holds the `ObjectSourceStore` rather than the raw `object_store` client, so
/// the `object_store` crate stays inside `munarium-store-objects` — the one
/// place that owns cloud client construction.
pub(crate) struct ObjectStoreFactory {
    pub(crate) store: Arc<munarium_store_objects::ObjectSourceStore>,
}

impl std::fmt::Debug for ObjectStoreFactory {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Nothing about the account, container or credential path: this is
        // formatted on failure paths that reach logs.
        f.write_str("ObjectStoreFactory")
    }
}

impl ArtifactStoreFactory for ObjectStoreFactory {
    fn store_for_prefix(&self, prefix: &str) -> Result<Arc<dyn ArtifactStore>> {
        let s = munarium_store_objects::artifacts::ObjectArtifactStore::from_source_store(
            &self.store,
            prefix,
        )
        .map_err(|e| KernelError::Storage(format!("artifact store: {e}")))?;
        Ok(Arc::new(s))
    }
}

/// The directory of `MUNARIUM_DATASTORE_ARTIFACT_STORE=file`.
pub(crate) fn local_artifact_root() -> Result<String> {
    std::env::var("MUNARIUM_DATASTORE_ARTIFACT_ROOT")
        .or_else(|_| {
            std::env::var("MUNARIUM_DATASTORE_LOCAL_ROOT")
                .map(|r| format!("{}/l2", r.trim_end_matches(['/', '\\'])))
        })
        .map_err(|_| {
            KernelError::InvalidInput(
                "MUNARIUM_DATASTORE_ARTIFACT_STORE=file needs \
                 MUNARIUM_DATASTORE_ARTIFACT_ROOT (or MUNARIUM_DATASTORE_LOCAL_ROOT, \
                 under which an l2/ directory is used)"
                    .into(),
            )
        })
}

fn artifact_store_kind() -> String {
    std::env::var("MUNARIUM_DATASTORE_ARTIFACT_STORE").unwrap_or_else(|_| "file".to_string())
}

/// Where L2 artifacts live for this deployment.
///
/// Built per call rather than cached on the state: it is used by builds and
/// by operator actions, not on the request path, and constructing it lazily
/// keeps a deployment that never mirrors from needing an artifact container
/// to exist.
pub(crate) fn artifact_store_factory(
    source: &crate::config::SourceStoreConfig,
) -> Result<Arc<dyn ArtifactStoreFactory>> {
    match artifact_store_kind().as_str() {
        "file" => {
            // A directory of its own, NOT the L1 cache root. L1 holds
            // hydrated copies that eviction may delete at any moment; L2 is
            // durable truth. One directory serving both would let the
            // evictor delete the only copy.
            let root = local_artifact_root()?;
            Ok(Arc::new(LocalStoreFactory::new(root)))
        }
        "az" | "s3" | "gcs" => {
            // The artifact container is a DIFFERENT container from sources,
            // sharing the account and the credential path. Reusing the
            // client would point artifacts at the sources container;
            // rebuilding the topology with a new container name reuses the
            // credential chain, which is the part worth sharing.
            let container = std::env::var("MUNARIUM_DATASTORE_ARTIFACT_CONTAINER")
                .unwrap_or_else(|_| "indexes".to_string());
            let store = artifact_object_store(source, &container)?;
            Ok(Arc::new(ObjectStoreFactory { store }))
        }
        other => Err(KernelError::InvalidInput(format!(
            "MUNARIUM_DATASTORE_ARTIFACT_STORE must be file|az|s3|gcs, got {other:?}"
        ))),
    }
}

impl AppState {
    /// The artifact catalog of a tenant. Status, verify, bind and promote need
    /// no build context, and so no staging directory: a Server that only
    /// answers requests has none.
    pub(crate) fn artifact_catalog(&self, tenant_id: &str) -> Result<ArtifactCatalog> {
        let pool = crate::postgres_only::INDEX_ARTIFACTS.pool(self)?;
        Ok(ArtifactCatalog::new(pool.clone(), tenant_id))
    }

    /// A tenant-scoped mirror-build context. It asks for the staging directory.
    pub fn mirror_context(&self, tenant_id: &str) -> Result<MirrorContext> {
        let pool = crate::postgres_only::INDEX_ARTIFACTS.pool(self)?;
        mirror_context(
            pool,
            &self.config.source_store,
            &self.config.instance_id,
            &self.metrics,
            tenant_id,
        )
    }

    /// [`Self::mirror_context`] for a build. It divides an index into parts
    /// only while every Server that may serve requests can search them. An
    /// older Server would refuse the index during a rolling update.
    pub(crate) async fn build_context(
        &self,
        tenant_id: &str,
        fence: Option<&JobFence>,
        signal: Option<&JobSignal>,
    ) -> Result<MirrorContext> {
        let mut ctx = self.mirror_context(tenant_id)?;
        ctx.job_fence = fence.cloned();
        ctx.job_signal = signal.cloned();
        if ctx.part_passages.is_some() {
            let obstacle = match crate::replica_fleet::index_parts_obstacle(self).await {
                Ok(obstacle) => obstacle,
                Err(e) => Some(e.to_string()),
            };
            if let Some(reason) = obstacle {
                tracing::info!(%reason, "this build seals the whole index into one artifact");
                ctx.part_passages = None;
            }
        }
        Ok(ctx)
    }

    /// `retrieval` for a build of a collection index. The new version stores
    /// only the passages of changed documents while every Server that may
    /// serve requests can read such a version. An older one would answer from
    /// the changed documents alone.
    pub(crate) async fn storing_changes(
        &self,
        retrieval: munarium_retrieval::Retrieval,
    ) -> Result<munarium_retrieval::Retrieval> {
        let mut from = munarium_retrieval::changed_rows_from(
            std::env::var("MUNARIUM_INDEX_CHANGED_ROWS_FROM")
                .ok()
                .as_deref(),
        )?;
        if from.is_some() {
            let obstacle = match crate::replica_fleet::changed_rows_obstacle(self).await {
                Ok(obstacle) => obstacle,
                Err(e) => Some(e.to_string()),
            };
            if let Some(reason) = obstacle {
                tracing::info!(%reason, "this build stores every passage of the version");
                from = None;
            }
        }
        Ok(retrieval.with_changed_rows_from(from))
    }

    /// `retrieval` for a queued build of `collection`. A large version keeps
    /// its passages only in the parts of its index if the operator set a size
    /// for that, the collection is searched there, and every Server that may
    /// serve requests does so.
    pub(crate) async fn keeping_passages_in_parts(
        &self,
        retrieval: munarium_retrieval::Retrieval,
        tenant: &str,
        collection: &str,
        spool: Option<munarium_retrieval::direct::DirectSpoolLimits>,
    ) -> Result<munarium_retrieval::Retrieval> {
        let mut from = passages_in_parts_from()?;
        if from.is_some() {
            let pool = crate::postgres_only::INDEX_ARTIFACTS.pool(self)?;
            let served = munarium_store_pg::rollout::RolloutSelector::new(pool.clone(), tenant)
                .get("collection", collection)
                .await?
                .is_some_and(|entry| entry.serving == "datastore");
            let obstacle = match rows_needed(spool, &artifact_store_kind(), served) {
                Some(reason) => Some(reason.to_owned()),
                None => match crate::replica_fleet::passages_in_parts_obstacle(self).await {
                    Ok(obstacle) => obstacle,
                    Err(e) => Some(e.to_string()),
                },
            };
            if let Some(reason) = obstacle {
                tracing::info!(%reason, collection, "this build stores its passages in PostgreSQL");
                from = None;
            }
        }
        Ok(retrieval.with_passages_in_parts_from(from))
    }
}

/// Why a build of a collection stores its passages in PostgreSQL, apart from
/// the other Servers.
fn rows_needed(
    spool: Option<munarium_retrieval::direct::DirectSpoolLimits>,
    artifact_store: &str,
    served_from_parts: bool,
) -> Option<&'static str> {
    match spool {
        None => Some("MUNARIUM_DATASTORE_DIRECT_SPOOL is not enabled"),
        Some(limits) if limits.seals_one_artifact() => {
            Some("MUNARIUM_DATASTORE_DIRECT_SEAL_BYTES makes one artifact of the whole index")
        }
        // Nobody can make a lost part again from PostgreSQL.
        Some(_) if artifact_store == "file" => {
            Some("MUNARIUM_DATASTORE_ARTIFACT_STORE=file is not an object store")
        }
        Some(_) if !served_from_parts => Some("the collection is searched in PostgreSQL"),
        Some(_) => None,
    }
}

/// The size from which the passages of a version are only in the parts of its
/// index. Nobody can make such a part again from PostgreSQL. A restore of the
/// database must therefore still find it, and that needs a recovery window.
pub(crate) fn passages_in_parts_from() -> Result<Option<u64>> {
    let from = munarium_retrieval::passages_in_parts_from(
        std::env::var("MUNARIUM_INDEX_PASSAGES_IN_PARTS_FROM")
            .ok()
            .as_deref(),
    )?;
    let window = crate::recovery_window::seconds().map_err(KernelError::InvalidInput)?;
    if from.is_some() && window.is_none() {
        return Err(KernelError::InvalidInput(
            "MUNARIUM_INDEX_PASSAGES_IN_PARTS_FROM needs MUNARIUM_RECOVERY_WINDOW_DAYS, so that \
             a restored database still finds the parts that hold its passages"
                .into(),
        ));
    }
    Ok(from)
}

fn mirror_context(
    pool: &sqlx::PgPool,
    source: &crate::config::SourceStoreConfig,
    node_id: &str,
    metrics: &Arc<crate::metrics::Metrics>,
    tenant_id: &str,
) -> Result<MirrorContext> {
    let staging_root = staging_root()?;

    // ClearView ART1/ART2: publication refuses a fleet-blocked pin in
    // `enforce` and reports it in `observe`. Read at the server edge
    // like every other datastore knob. An unknown mode refuses the build
    // rather than publishing as if `off`, as it refuses to arm serving.
    let damage_mode = munarium_retrieval::damage::DamageMode::parse(
        &std::env::var("MUNARIUM_ARTIFACT_DAMAGE_MODE").unwrap_or_default(),
    )?;

    Ok(MirrorContext {
        part_passages: munarium_retrieval::parts::part_passages(
            std::env::var("MUNARIUM_DATASTORE_PART_PASSAGES")
                .ok()
                .as_deref(),
        )?,
        publication_damage: munarium_retrieval::damage::PublicationGate::for_mode(
            damage_mode,
            pool.clone(),
            tenant_id,
        ),
        catalog: ArtifactCatalog::new(pool.clone(), tenant_id),
        attempts: BuildAttempts::new(pool.clone(), tenant_id),
        stores: artifact_store_factory(source)?,
        node_id: node_id.to_owned(),
        staging_root,
        artifact_prefix: std::env::var("MUNARIUM_DATASTORE_ARTIFACT_PREFIX")
            .unwrap_or_else(|_| "v1".to_string()),
        tenant_path_hash: tenant_path_hash(tenant_id),
        faults: None,
        observer: Some(Arc::new(MetricsObserver::new(metrics.clone()))),
        // The exact/approximate decision for direct builds, read at the
        // server edge like every other datastore env knob.
        vector_policy: munarium_retrieval::mirror::VectorPolicy::from_env(),
        // Synchronous by default; the builder loop sets the claim's fence.
        job_fence: None,
        job_signal: None,
    })
}

/// The per-tenant path element in an object key.
///
/// A hash, never the tenant id: object keys appear in storage inventories,
/// access logs, diagnostic exports and support tickets, and a container listing
/// should not enumerate the customer list. Truncated to 32 hex characters,
/// which is far beyond collision risk for a tenant population and keeps keys
/// readable.
pub fn tenant_path_hash(tenant_id: &str) -> String {
    use sha2::Digest as _;
    let digest = sha2::Sha256::digest(tenant_id.as_bytes());
    hex::encode(digest)[..32].to_string()
}

/// Build an object client for the artifact container.
///
/// The topology is re-derived from the source-store configuration with the
/// container replaced: the credential path — managed identity, SAS, the ambient
/// AWS chain — is the part worth sharing, and reusing the source client itself
/// would point artifacts at the sources container.
pub(crate) fn artifact_object_store(
    source: &crate::config::SourceStoreConfig,
    container: &str,
) -> Result<Arc<munarium_store_objects::ObjectSourceStore>> {
    use crate::config::{BlobAuthConfig, SourceStoreConfig as S};
    let store = match source {
        S::Azure {
            account,
            auth,
            endpoint,
            ..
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
                container: container.to_string(),
                auth,
                endpoint: endpoint.clone(),
            })?
        }
        S::S3 {
            region,
            endpoint,
            force_path_style,
            access_key_id,
            secret_access_key,
            ..
        } => munarium_store_objects::ObjectSourceStore::s3(munarium_store_objects::S3Config {
            bucket: container.to_string(),
            region: region.clone(),
            endpoint: endpoint.clone(),
            force_path_style: *force_path_style,
            access_key_id: access_key_id.clone(),
            secret_access_key: secret_access_key.clone(),
        })?,
        S::Gcs {
            service_account_json,
            ..
        } => munarium_store_objects::ObjectSourceStore::gcs(munarium_store_objects::GcsConfig {
            bucket: container.to_string(),
            service_account_json: service_account_json.clone(),
        })?,
        // `file`, `pg` and `mem` source stores have no cloud credential path to
        // share. Refusing is better than silently falling back to local files,
        // which would put durable truth on a disk the next restart discards --
        // and a local posture is available deliberately, as
        // MUNARIUM_DATASTORE_ARTIFACT_STORE=file.
        other => {
            return Err(KernelError::InvalidInput(format!(
                "MUNARIUM_DATASTORE_ARTIFACT_STORE names a cloud object store but the source store is {other:?}, which has no cloud client to share a credential path with;                  set MUNARIUM_DATASTORE_ARTIFACT_STORE=file for a local posture"
            )))
        }
    };
    Ok(Arc::new(store))
}

// ---------------------------------------------------------------------------
// Operations
// ---------------------------------------------------------------------------

pub async fn op_artifact_status(
    state: &AppState,
    tenant_id: &str,
    index_version_id: &str,
) -> Result<dto::IndexArtifactStatusDto> {
    let catalog = state.artifact_catalog(tenant_id)?;
    let artifacts = catalog
        .artifacts_for_version(index_version_id)
        .await?
        .into_iter()
        .map(|a| dto::IndexArtifactDto {
            artifact_id: a.artifact_id,
            engine_id: a.engine_id,
            state: a.state.as_str().to_string(),
            format_version: a.format_version,
            bytes_len: a.bytes_len,
            file_count: a.file_count,
            artifact_plan_sha256: a.artifact_plan_sha256,
        })
        .collect();

    let mut bindings = Vec::new();
    for slot in [
        BindingSlot::Staged,
        BindingSlot::Shadow,
        BindingSlot::Serving,
    ] {
        if let Some(b) = catalog.binding(index_version_id, slot).await? {
            bindings.push(dto::IndexArtifactBindingDto {
                slot: slot.as_str().to_string(),
                artifact_id: b.artifact_id,
                generation: b.generation,
            });
        }
    }

    Ok(dto::IndexArtifactStatusDto {
        index_version_id: index_version_id.to_string(),
        artifacts,
        bindings,
    })
}

/// Re-verify every catalogued artifact of a version, against its stored bytes.
///
/// The check is the real one: fetch the canonical L2 manifest, hash it against
/// the artifact id, then open the artifact — verifying every component and
/// running its probes. Reading the catalog's `artifact_manifest` projection
/// would verify the database against itself.
pub async fn op_verify_artifacts(
    state: &AppState,
    tenant_id: &str,
    index_version_id: &str,
) -> Result<Vec<dto::IndexArtifactVerifyDto>> {
    let catalog = state.artifact_catalog(tenant_id)?;
    let stores = artifact_store_factory(&state.config.source_store)?;
    let rows = catalog.artifacts_for_version(index_version_id).await?;
    if rows.is_empty() {
        return Err(KernelError::NotFound {
            kind: "index artifact",
            id: index_version_id.to_string(),
        });
    }

    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let store = stores.store_for_prefix(&row.artifact_uri)?;
        let artifact_id = row.artifact_id.clone();
        // Opening an artifact is CPU- and IO-bound synchronous work: hashing
        // every component and materializing a lexical index. It runs on the
        // blocking pool so a verify cannot stall the async runtime.
        let opened = tokio::task::spawn_blocking(move || {
            OpenShard::open(
                store.as_ref(),
                &artifact_id,
                &ReaderCapabilities::v1(),
                &Limits::default(),
            )
            .map(|_| ())
        })
        .await
        .map_err(|e| KernelError::Storage(format!("verify task: {e}")))?;

        out.push(match opened {
            Ok(()) => dto::IndexArtifactVerifyDto {
                artifact_id: row.artifact_id,
                verified: true,
                detail: None,
            },
            Err(e) => {
                let mut detail = e.to_string();
                detail.truncate(500);
                dto::IndexArtifactVerifyDto {
                    artifact_id: row.artifact_id,
                    verified: false,
                    detail: Some(detail),
                }
            }
        });
    }
    Ok(out)
}

/// Mirror one index version.
pub async fn op_rebuild_artifact(
    state: &AppState,
    tenant_id: &str,
    index_version_id: &str,
) -> Result<dto::IndexArtifactBuildDto> {
    op_rebuild_artifact_fenced(state, tenant_id, index_version_id, None, None).await
}

/// [`op_rebuild_artifact`] for a queued rebuild job, fenced by its claim
/// (ClearView R4). `None` is the synchronous operation.
pub async fn op_rebuild_artifact_fenced(
    state: &AppState,
    tenant_id: &str,
    index_version_id: &str,
    fence: Option<&JobFence>,
    signal: Option<&JobSignal>,
) -> Result<dto::IndexArtifactBuildDto> {
    let ctx = state.build_context(tenant_id, fence, signal).await?;
    let outcome = state
        .retrieval_for(tenant_id)?
        .rebuild_version(&ctx, index_version_id)
        .await?;
    Ok(build_result(index_version_id, outcome))
}

/// Bind a verified artifact into the `staged` or `shadow` slot.
///
/// The slot restriction is enforced twice on purpose: here, so the API's
/// contract is explicit, and inside `ArtifactCatalog::rebind`, so no future
/// caller acquires a serving-slot bypass by linking against the catalog.
pub async fn op_bind_artifact(
    state: &AppState,
    tenant_id: &str,
    index_version_id: &str,
    req: &dto::IndexArtifactBindRequest,
    actor: &str,
) -> Result<dto::IndexArtifactBindingDto> {
    let slot = BindingSlot::parse(&req.slot)?;
    if slot == BindingSlot::Serving {
        return Err(KernelError::InvalidInput(
            "the serving slot is changed by promotion, not by bind; this operation accepts staged and shadow only"
                .into(),
        ));
    }
    let catalog = state.artifact_catalog(tenant_id)?;
    let bound = match req.expected_generation {
        None => {
            catalog
                .bind_new(
                    index_version_id,
                    slot,
                    &req.artifact_id,
                    actor,
                    req.reason.as_deref(),
                )
                .await?
        }
        Some(expected) => {
            catalog
                .rebind(
                    index_version_id,
                    slot,
                    &req.artifact_id,
                    expected,
                    actor,
                    req.reason.as_deref(),
                )
                .await?
        }
    };
    Ok(dto::IndexArtifactBindingDto {
        slot: bound.slot.as_str().to_string(),
        artifact_id: bound.artifact_id,
        generation: bound.generation,
    })
}

/// Promote the `staged` binding into `serving` (§7.3).
///
/// Before the catalog's atomic CAS runs, the FLEET gate is evaluated here:
/// for every `retrieval_plane_expectations` row in this environment, the node
/// snapshots must show at least the expected number of fresh, ready nodes at
/// the required plane and revision. Expectations are deployment truth written
/// by automation; NO rows means no fleet contract has been declared, and the
/// promotion proceeds on the catalog checks alone — a single-replica dev
/// posture the plan explicitly allows, with the production posture being that
/// automation declares its expectations.
///
/// The gate proves two things per expectation row: the fleet is FRESH and
/// ready (node snapshots), and — when `minimum_open_nodes` asks for it — the
/// staged candidate is already OPEN on at least that many distinct nodes
/// (residency snapshots, which the readiness warmer writes every sweep).
/// That is §7.3 step 2's cutover condition: a promotion must never make an
/// artifact serving-required before the fleet holds it.
pub async fn op_promote_artifact(
    state: &AppState,
    tenant_id: &str,
    index_version_id: &str,
    req: &dto::IndexArtifactPromoteRequest,
    actor: &str,
) -> Result<dto::IndexArtifactBindingDto> {
    let expected = (
        req.expected_staged_generation,
        req.expected_serving_generation,
    );
    check_promotion(state, tenant_id, index_version_id, Some(expected)).await?;
    let bound = state
        .artifact_catalog(tenant_id)?
        .promote_staged(
            index_version_id,
            req.expected_staged_generation,
            req.expected_serving_generation,
            actor,
            req.reason.as_deref(),
        )
        .await?;
    Ok(dto::IndexArtifactBindingDto {
        slot: bound.slot.as_str().to_string(),
        artifact_id: bound.artifact_id,
        generation: bound.generation,
    })
}

fn fleet<'a>(environment: &'a str, expected: &'a storage_report::Expectation) -> Fleet<'a> {
    Fleet {
        environment,
        plane: &expected.plane,
        revision: &expected.deployment_revision,
        fresh_secs: crate::storage_api::STALE_AFTER_SECS as f64,
    }
}

/// `open_for` names the generations of the staged and the serving binding of
/// a caller who may promote. A promotion that is refused only because the
/// artifact is not open then has it opened.
pub(crate) async fn check_promotion(
    state: &AppState,
    tenant_id: &str,
    index_version_id: &str,
    open_for: Option<(i64, i64)>,
) -> Result<()> {
    let pool = crate::postgres_only::INDEX_PROMOTION.pool(state)?;

    let env = state.deployment_environment_id();
    let expectations = storage_report::expectations(pool, &env, None).await?;
    for exp in &expectations {
        let (plane, revision) = (&exp.plane, &exp.deployment_revision);
        let (minimum, required_mode) = (exp.minimum_fresh_nodes, &exp.required_mode);
        let fresh = fleet(&env, exp).ready(pool, required_mode).await?;
        if fresh < minimum as i64 {
            return Err(KernelError::InvalidInput(format!(
                "plane {plane}@{revision} expects {minimum} fresh ready node(s) in mode                  {required_mode}; observed {fresh}. Promotion waits for the fleet, not the other way around"
            )));
        }
    }

    let catalog = state.artifact_catalog(tenant_id)?;

    // The staged-open half of the fleet gate needs the staged ARTIFACT id,
    // read before the CAS. A rebind between this read and the CAS is caught
    // by the CAS itself (the caller supplied the staged generation), so the
    // read does not need its own lock.
    let staged = catalog
        .binding(index_version_id, BindingSlot::Staged)
        .await?
        .ok_or_else(|| {
            KernelError::InvalidInput(format!(
                "no staged binding for {index_version_id}; there is nothing to promote"
            ))
        })?;
    let gate = state.server_role().gate(env.clone());
    // Nothing opens a version that was never in use until it is asked for.
    let open_it = || async {
        let Some((staged_generation, serving_generation)) = open_for else {
            return Ok(());
        };
        let serving = catalog
            .binding(index_version_id, BindingSlot::Serving)
            .await?
            .map_or(0, |b| b.generation);
        if (staged.generation, serving) != (staged_generation, serving_generation) {
            return Err(KernelError::InvalidInput(format!(
                "staged is at generation {} and serving at {serving}, not {staged_generation} and {serving_generation}; re-read the bindings and decide again",
                staged.generation
            )));
        }
        let artifact = catalog
            .artifact(index_version_id, &staged.artifact_id)
            .await?;
        if !artifact.is_some_and(|a| a.state == ArtifactState::Verified) {
            return Err(KernelError::InvalidInput(format!(
                "staged artifact {} is not verified; a promotion asserts servability",
                staged.artifact_id
            )));
        }
        let retrieval = state.retrieval_for(tenant_id)?;
        retrieval
            .reference()
            .open_before_promotion(&gate, index_version_id)
            .await
    };
    for exp in &expectations {
        let (plane, revision) = (&exp.plane, &exp.deployment_revision);
        let minimum_open = exp.minimum_open_nodes;
        if minimum_open <= 0 {
            continue;
        }
        let open = fleet(&env, exp)
            .with_open(pool, tenant_id, index_version_id, &staged.artifact_id)
            .await?;
        if open < minimum_open as i64 {
            open_it().await?;
            return Err(KernelError::InvalidInput(format!(
                "plane {plane}@{revision} expects the staged candidate open on {minimum_open} \
                 node(s); observed {open}. If the collection is not served from the datastore, \
                 set prewarm_staged=true; try again in a minute"
            )));
        }
    }

    let holders = gate
        .holders(pool, tenant_id, index_version_id, &staged.artifact_id)
        .await?;
    if !gate.admits(holders) {
        open_it().await?;
        return Err(KernelError::InvalidInput(format!(
            "{} of {} live search Servers have the staged artifact open. Promotion waits until all have; try again in a minute",
            holders.open, holders.live
        )));
    }
    if holders.live < i64::from(gate.listed) {
        tracing::warn!(
            index_version_id,
            live = holders.live,
            listed = gate.listed,
            "an artifact is promoted while search Servers are missing"
        );
    }

    Ok(())
}

/// Mirror every serving-required version of a collection.
pub async fn op_backfill_collection(
    state: &AppState,
    tenant_id: &str,
    collection_id: &str,
) -> Result<dto::IndexArtifactBackfillResponse> {
    op_backfill_collection_fenced(state, tenant_id, collection_id, None, None).await
}

/// [`op_backfill_collection`] for a queued backfill job, fenced by its claim
/// (ClearView R4): every version's attempt is linked to the claim and
/// publishes only through an intent committed while it is current. `None` is
/// the synchronous operation.
pub async fn op_backfill_collection_fenced(
    state: &AppState,
    tenant_id: &str,
    collection_id: &str,
    fence: Option<&JobFence>,
    signal: Option<&JobSignal>,
) -> Result<dto::IndexArtifactBackfillResponse> {
    let ctx = state.build_context(tenant_id, fence, signal).await?;

    // The policy comes from the scope's own rollout row when it has one, so a
    // backfill covers exactly what the selector will later demand. A scope with
    // no row has not been configured, and the default is the safe one.
    let selector = munarium_store_pg::rollout::RolloutSelector::new(
        state
            .pg_pool()
            .ok_or_else(|| KernelError::InvalidInput("the postgres store is required".into()))?
            .clone(),
        tenant_id,
    );
    let policy = match selector.get("collection", collection_id).await? {
        Some(entry) => RequiredVersionsPolicy::parse(&entry.required_versions_policy)?,
        None => RequiredVersionsPolicy::ActivePinnedAndHorizon,
    };
    // The SAME horizon retention and eviction use. Two of them computing it
    // separately is how a version becomes evictable while a session still
    // holds it.
    let horizon =
        i64::try_from(state.datastore_capabilities().pin_horizon_secs).unwrap_or(i64::MAX);

    let report = state
        .retrieval_for(tenant_id)?
        .backfill_collection(&ctx, collection_id, policy, horizon)
        .await?;

    Ok(dto::IndexArtifactBackfillResponse {
        collection_id: report.scope_id.clone(),
        policy: report.policy.to_string(),
        complete: report.is_complete(),
        versions: report
            .versions
            .iter()
            .map(|v| dto::IndexArtifactBackfillVersionDto {
                index_version_id: v.index_version_id.clone(),
                reason: match v.reason {
                    munarium_retrieval::RequiredReason::Active => "active".into(),
                    munarium_retrieval::RequiredReason::WithinHorizon => "within_horizon".into(),
                },
                outcome: match &v.result {
                    BackfillOutcome::Mirror(outcome) => outcome_label(outcome).into(),
                    BackfillOutcome::RetentionUnavailable => "retention-unavailable".into(),
                    BackfillOutcome::Failed(_) => "failed".into(),
                },
                error: match &v.result {
                    BackfillOutcome::Failed(error) => Some(error.chars().take(500).collect()),
                    _ => None,
                },
            })
            .collect(),
    })
}

fn outcome_label(o: &MirrorOutcome) -> &'static str {
    match o {
        MirrorOutcome::Published { .. } => "published",
        MirrorOutcome::Converged { .. } => "converged",
        MirrorOutcome::AlreadyBuilt { .. } => "already_built",
        MirrorOutcome::AlreadyRunning { .. } => "deferred",
    }
}

fn build_result(index_version_id: &str, outcome: MirrorOutcome) -> dto::IndexArtifactBuildDto {
    let label = outcome_label(&outcome).to_string();
    match outcome {
        MirrorOutcome::Published {
            artifact_id,
            chunks,
            bound_staged,
        } => dto::IndexArtifactBuildDto {
            index_version_id: index_version_id.to_string(),
            outcome: label,
            artifact_id: Some(artifact_id),
            chunks,
            bound_staged,
        },
        MirrorOutcome::Converged { artifact_id } | MirrorOutcome::AlreadyBuilt { artifact_id } => {
            dto::IndexArtifactBuildDto {
                index_version_id: index_version_id.to_string(),
                outcome: label,
                artifact_id: Some(artifact_id),
                chunks: 0,
                bound_staged: false,
            }
        }
        MirrorOutcome::AlreadyRunning { .. } => dto::IndexArtifactBuildDto {
            index_version_id: index_version_id.to_string(),
            outcome: label,
            // Deliberately not the holder's node id: it is a hostname-shaped
            // internal identifier and this response crosses a tenant boundary.
            artifact_id: None,
            chunks: 0,
            bound_staged: false,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The tenant never appears in an object key in clear. A container listing
    /// or an access log should not enumerate the customer list.
    #[test]
    fn the_tenant_path_element_is_a_hash() {
        let h = tenant_path_hash("acme-corp");
        assert_eq!(h.len(), 32);
        assert!(h.chars().all(|c| c.is_ascii_hexdigit()));
        assert!(!h.contains("acme"));
        assert_eq!(h, tenant_path_hash("acme-corp"), "and it is stable");
        assert_ne!(h, tenant_path_hash("acme-corp2"));
    }

    /// Passages leave PostgreSQL only if an object store holds the parts and
    /// the build makes parts.
    #[test]
    fn rows_stay_until_parts_can_replace_them() {
        let limits = munarium_retrieval::direct::DirectSpoolLimits::new(1, 1 << 20, 1 << 20);
        let limits = limits.unwrap();
        for store in ["az", "s3", "gcs"] {
            assert_eq!(rows_needed(Some(limits), store, true), None);
        }
        let bounded = limits.with_seal_bytes(1 << 20).unwrap();
        for (spool, store, served, setting) in [
            (None, "s3", true, "DIRECT_SPOOL"),
            (Some(bounded), "s3", true, "SEAL_BYTES"),
            (Some(limits), "file", true, "ARTIFACT_STORE"),
            (Some(limits), "s3", false, "searched in PostgreSQL"),
        ] {
            let reason = rows_needed(spool, store, served).unwrap();
            assert!(reason.contains(setting), "{reason}");
        }
    }

    /// A `pg` or `mem` source store has no cloud credential path to borrow.
    /// Refusing beats falling back to local files, which would put durable
    /// truth on a disk the next restart discards.
    #[test]
    fn a_cloud_artifact_store_over_a_non_cloud_source_store_is_refused() {
        assert!(artifact_object_store(&crate::config::SourceStoreConfig::Pg, "indexes").is_err());
        assert!(artifact_object_store(&crate::config::SourceStoreConfig::Mem, "indexes").is_err());
    }

    /// A Server that only answers requests has no staging directory. It reads,
    /// verifies, binds and promotes a sealed index. Only a build asks for one.
    /// A child process holds the environment without the two variables.
    #[tokio::test]
    async fn only_a_build_needs_the_staging_directory() {
        const CHILD: &str = "NO_STAGING_TEST_CHILD";
        let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
            eprintln!("UNAVAILABLE: requires MUNARIUM_TEST_DATABASE_URL");
            return;
        };
        if std::env::var_os(CHILD).is_none() {
            let artifacts = tempfile::tempdir().unwrap();
            let child = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "datastore_builds::tests::only_a_build_needs_the_staging_directory",
                ])
                .env(CHILD, "1")
                .env("MUNARIUM_DATASTORE_ARTIFACT_STORE", "file")
                .env("MUNARIUM_DATASTORE_ARTIFACT_ROOT", artifacts.path())
                .env_remove("MUNARIUM_DATASTORE_STAGING_ROOT")
                .env_remove("MUNARIUM_DATASTORE_LOCAL_ROOT")
                .output()
                .unwrap();
            let log = String::from_utf8_lossy(&child.stdout);
            assert!(child.status.success() && log.contains("1 passed"), "{log}");
            return;
        }

        let tenant = format!("no-staging-{}", uuid::Uuid::new_v4().simple());
        let auth = crate::config::AuthMode::Static(Vec::new());
        let mut config = crate::providers_api::usage_tests::test_config(Some(url), auth, false);
        config.source_store = crate::config::SourceStoreConfig::Pg;
        let state = AppState::new(config).await.unwrap();
        let catalog = state.artifact_catalog(&tenant).unwrap();
        catalog
            .insert_sealed(&munarium_store_pg::artifacts::NewArtifact {
                index_version_id: "v1".into(),
                artifact_id: "artifact-a".into(),
                engine_id: "test".into(),
                format_version: 1,
                artifact_uri: "example".into(),
                artifact_plan: serde_json::json!({}),
                artifact_plan_sha256: "a".repeat(64),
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
            .mark_verified("v1", "artifact-a", "test")
            .await
            .unwrap();

        let bind = dto::IndexArtifactBindRequest {
            slot: "staged".into(),
            artifact_id: "artifact-a".into(),
            expected_generation: None,
            reason: None,
        };
        op_bind_artifact(&state, &tenant, "v1", &bind, "test")
            .await
            .unwrap();
        let status = op_artifact_status(&state, &tenant, "v1").await.unwrap();
        assert_eq!(status.bindings.len(), 1);
        // Nothing is stored under this name: verify answers, and says so.
        let verified = op_verify_artifacts(&state, &tenant, "v1").await.unwrap();
        assert!(!verified[0].verified);
        let promote = dto::IndexArtifactPromoteRequest {
            expected_staged_generation: 1,
            expected_serving_generation: 0,
            reason: None,
        };
        let serving = op_promote_artifact(&state, &tenant, "v1", &promote, "test")
            .await
            .unwrap();
        assert_eq!(serving.slot, "serving");

        let refused = op_rebuild_artifact(&state, &tenant, "v1")
            .await
            .unwrap_err();
        assert!(matches!(refused, KernelError::InvalidInput(_)), "{refused}");
        assert!(
            refused
                .to_string()
                .contains("MUNARIUM_DATASTORE_STAGING_ROOT"),
            "{refused}"
        );
    }

    #[tokio::test]
    async fn startup_sweep_reclaims_only_unlocked_orphans_in_its_staging_root() {
        use munarium_store_pg::attempts::{tenants_with_sealed_attempts, AttemptState};
        use std::fs;
        let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
            eprintln!("SKIPPED: MUNARIUM_TEST_DATABASE_URL is unset");
            return;
        };
        let nonce = uuid::Uuid::new_v4().simple();
        let tenant = format!("bounded-sweep-{nonce}");
        let node = format!("builder-{nonce}");
        let other = format!("old-builder-{nonce}");
        let store = munarium_store_pg::PgStore::connect(&url, &tenant)
            .await
            .unwrap();
        let pool = store.pool();
        let attempts = BuildAttempts::new(pool.clone(), &tenant);
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let cases = [
            ("crashed", &node, "running", true),
            ("live", &node, "running", false),
            ("locked", &node, "running", true),
            ("foreign", &other, "running", true),
            ("terminal-foreign", &other, "failed", true),
            ("other-root", &node, "failed", true),
        ];
        let mut stages = std::collections::HashMap::new();
        for (case, owner, state, expired) in cases {
            let id = format!("att-{}", uuid::Uuid::new_v4().simple());
            sqlx::query(
                "INSERT INTO index_build_attempts
                    (tenant_id, attempt_id, index_version_id, artifact_plan_sha256,
                     mode, state, owner_node_id, lease_expires_at)
                 VALUES ($1, $2, $3, $4, 'direct', $5, $6,
                     now() + CASE WHEN $7 THEN interval '-1 hour' ELSE interval '1 hour' END)",
            )
            .bind(&tenant)
            .bind(&id)
            .bind(case)
            .bind("fictional-plan")
            .bind(state)
            .bind(owner)
            .bind(expired)
            .execute(pool)
            .await
            .unwrap();
            let path = if case == "other-root" {
                outside.path()
            } else {
                root.path()
            }
            .join(&id);
            fs::create_dir(&path).unwrap();
            fs::write(path.join(".bounded-seal"), b"").unwrap();
            fs::write(path.join("fictional-work"), b"test").unwrap();
            stages.insert(case, (id, path));
        }
        let locked = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(stages["locked"].1.join(".bounded-seal"))
            .unwrap();
        locked.lock().unwrap();
        assert!(tenants_with_sealed_attempts(pool, &node)
            .await
            .unwrap()
            .is_empty());

        let staging_root = root.path().to_path_buf();
        assert_eq!(
            sweep_bounded_stages(pool, &node, staging_root.clone())
                .await
                .unwrap(),
            2
        );
        for case in ["crashed", "terminal-foreign"] {
            assert!(!stages[case].1.exists(), "{case} should be reclaimed");
        }
        for case in ["live", "locked", "foreign", "other-root"] {
            assert!(stages[case].1.is_dir(), "{case} should stay intact");
        }
        assert_eq!(
            attempts
                .get(&stages["crashed"].0)
                .await
                .unwrap()
                .unwrap()
                .state,
            AttemptState::Expired
        );
        let expiry_code: Option<String> = sqlx::query_scalar(
            "SELECT failure_code FROM index_build_attempts WHERE tenant_id = $1 AND attempt_id = $2",
        )
        .bind(&tenant)
        .bind(&stages["crashed"].0)
        .fetch_one(pool)
        .await
        .unwrap();
        assert_eq!(expiry_code.as_deref(), Some("lease_expired"));
        for case in ["live", "locked", "foreign"] {
            assert_eq!(
                attempts.get(&stages[case].0).await.unwrap().unwrap().state,
                AttemptState::Running
            );
        }
        drop(locked);
        assert_eq!(
            sweep_bounded_stages(pool, &node, staging_root)
                .await
                .unwrap(),
            1
        );
        assert!(!stages["locked"].1.exists());
    }
}

// ---------------------------------------------------------------------------
// REST handlers
// ---------------------------------------------------------------------------
//
// Reads need only a valid tenant token; the three that do work need `rw`.
// A rebuild or a backfill spends real CPU, real object-storage writes and real
// build slots, so it is a write even though it changes nothing a query can see.

type ApiResult<T> = std::result::Result<T, ApiError>;

/// GET /v1/index-artifacts/{index_version_id}
#[utoipa::path(
    get,
    path = "/v1/index-artifacts/{index_version_id}",
    tag = "index-artifacts",
    params(("index_version_id" = String, Path, description = "logical index version id")),
    responses((status = 200, description = "artifacts and bindings for this version", body = dto::IndexArtifactStatusDto))
)]
pub async fn artifact_status(
    axum::extract::State(state): axum::extract::State<Arc<AppState>>,
    axum::extract::Path(index_version_id): axum::extract::Path<String>,
    headers: axum::http::HeaderMap,
) -> ApiResult<axum::Json<dto::IndexArtifactStatusDto>> {
    let ctx = crate::rest::auth_ctx(&state, &headers)?;
    Ok(axum::Json(
        op_artifact_status(&state, &ctx.tenant_id, &index_version_id).await?,
    ))
}

/// POST /v1/index-artifacts/{index_version_id}/verify
#[utoipa::path(
    post,
    path = "/v1/index-artifacts/{index_version_id}/verify",
    tag = "index-artifacts",
    params(("index_version_id" = String, Path, description = "logical index version id")),
    responses(
        (status = 200, description = "each artifact re-verified against its stored bytes", body = dto::IndexArtifactVerifyResponse),
        (status = 404, description = "no artifact is catalogued for this version")
    )
)]
pub async fn verify_artifacts(
    axum::extract::State(state): axum::extract::State<Arc<AppState>>,
    axum::extract::Path(index_version_id): axum::extract::Path<String>,
    headers: axum::http::HeaderMap,
) -> ApiResult<axum::Json<dto::IndexArtifactVerifyResponse>> {
    let ctx = crate::rest::auth_ctx(&state, &headers)?;
    ctx.require_rw()?;
    Ok(axum::Json(dto::IndexArtifactVerifyResponse {
        results: op_verify_artifacts(&state, &ctx.tenant_id, &index_version_id).await?,
        index_version_id,
    }))
}

/// POST /v1/index-artifacts/{index_version_id}/rebuild
#[utoipa::path(
    post,
    path = "/v1/index-artifacts/{index_version_id}/rebuild",
    tag = "index-artifacts",
    params(("index_version_id" = String, Path, description = "logical index version id")),
    responses(
        (status = 200, description = "what the build did", body = dto::IndexArtifactBuildDto),
        (status = 404, description = "no such index version"),
        (status = 409, description = "artifact-blocked: the build's result is a fleet-blocked artifact (MUNARIUM_ARTIFACT_DAMAGE_MODE=enforce); nothing was published, and only a verified repair clears it")
    )
)]
pub async fn rebuild_artifact(
    axum::extract::State(state): axum::extract::State<Arc<AppState>>,
    axum::extract::Path(index_version_id): axum::extract::Path<String>,
    headers: axum::http::HeaderMap,
) -> ApiResult<axum::Json<dto::IndexArtifactBuildDto>> {
    let ctx = crate::rest::auth_ctx(&state, &headers)?;
    ctx.require_rw()?;
    Ok(axum::Json(
        op_rebuild_artifact(&state, &ctx.tenant_id, &index_version_id).await?,
    ))
}

/// POST /v1/collections/{collection_id}/activate-index
///
/// The §7.3 logical activation the direct-build path was missing on the wire:
/// jobs build and the promote endpoint moves bindings, but until this route
/// the final CAS on the ACTIVE pointer existed only as a library call. For a
/// datastore-routed collection the guard refuses a version with no verified
/// serving binding, so the order is build -> promote -> activate, and running
/// it out of order fails loudly.
#[utoipa::path(
    post,
    path = "/v1/collections/{collection_id}/activate-index",
    tag = "index-artifacts",
    params(("collection_id" = String, Path, description = "collection id")),
    request_body = dto::CollectionIndexActivateRequest,
    responses(
        (status = 200, description = "the CAS outcome and the resulting active version", body = dto::CollectionIndexActivateResponse),
        (status = 400, description = "no serving binding on a datastore-routed collection, or invalid input")
    )
)]
pub async fn activate_collection_index(
    axum::extract::State(state): axum::extract::State<Arc<AppState>>,
    axum::extract::Path(collection_id): axum::extract::Path<String>,
    headers: axum::http::HeaderMap,
    crate::rest::ProblemJson(req): crate::rest::ProblemJson<dto::CollectionIndexActivateRequest>,
) -> ApiResult<axum::Json<dto::CollectionIndexActivateResponse>> {
    let ctx = crate::rest::auth_ctx(&state, &headers)?;
    crate::dashboard::approvals::guard(&state, "collection.index.activate")?;
    Ok(axum::Json(
        op_activate_collection_index(&state, &ctx, &collection_id, &req).await?,
    ))
}

pub(crate) async fn op_activate_collection_index(
    state: &AppState,
    ctx: &crate::state::TenantCtx,
    collection_id: &str,
    req: &dto::CollectionIndexActivateRequest,
) -> munarium_core::Result<dto::CollectionIndexActivateResponse> {
    ctx.require_rw()?;
    let retrieval = state.retrieval_for(&ctx.tenant_id)?;
    let activation = retrieval
        .activate_collection_index_cas(
            collection_id,
            &req.index_version_id,
            req.expected_active.as_deref(),
        )
        .await?;
    let active = retrieval.active_collection_index(collection_id).await?;
    Ok(dto::CollectionIndexActivateResponse {
        activated: activation == Activation::Active,
        waits: activation == Activation::Waits,
        active,
    })
}

/// POST /v1/index-artifacts/{index_version_id}/bind
#[utoipa::path(
    post,
    path = "/v1/index-artifacts/{index_version_id}/bind",
    tag = "index-artifacts",
    params(("index_version_id" = String, Path, description = "logical index version id")),
    request_body = dto::IndexArtifactBindRequest,
    responses(
        (status = 200, description = "the slot's new occupant and generation", body = dto::IndexArtifactBindingDto),
        (status = 404, description = "no such artifact"),
        (status = 400, description = "serving slot, unverified artifact, occupied slot without an expected generation, or a stale generation")
    )
)]
pub async fn bind_artifact(
    axum::extract::State(state): axum::extract::State<Arc<AppState>>,
    axum::extract::Path(index_version_id): axum::extract::Path<String>,
    headers: axum::http::HeaderMap,
    crate::rest::ProblemJson(req): crate::rest::ProblemJson<dto::IndexArtifactBindRequest>,
) -> ApiResult<axum::Json<dto::IndexArtifactBindingDto>> {
    let ctx = crate::rest::auth_ctx(&state, &headers)?;
    ctx.require_rw()?;
    Ok(axum::Json(
        op_bind_artifact(
            &state,
            &ctx.tenant_id,
            &index_version_id,
            &req,
            &format!("api:{}", ctx.role),
        )
        .await?,
    ))
}

/// POST /v1/index-artifacts/{index_version_id}/promote
#[utoipa::path(
    post,
    path = "/v1/index-artifacts/{index_version_id}/promote",
    tag = "index-artifacts",
    params(("index_version_id" = String, Path, description = "logical index version id")),
    request_body = dto::IndexArtifactPromoteRequest,
    responses(
        (status = 200, description = "the serving slot after the promotion", body = dto::IndexArtifactBindingDto),
        (status = 400, description = "no staged binding, stale generations, unverified artifact, or an unmet fleet expectation")
    )
)]
pub async fn promote_artifact(
    axum::extract::State(state): axum::extract::State<Arc<AppState>>,
    axum::extract::Path(index_version_id): axum::extract::Path<String>,
    headers: axum::http::HeaderMap,
    crate::rest::ProblemJson(req): crate::rest::ProblemJson<dto::IndexArtifactPromoteRequest>,
) -> ApiResult<axum::Json<dto::IndexArtifactBindingDto>> {
    let ctx = crate::rest::auth_ctx(&state, &headers)?;
    crate::dashboard::approvals::guard(&state, "index.promote")?;
    ctx.require_rw()?;
    Ok(axum::Json(
        op_promote_artifact(
            &state,
            &ctx.tenant_id,
            &index_version_id,
            &req,
            &format!("api:{}", ctx.role),
        )
        .await?,
    ))
}

/// POST /v1/index-artifacts/backfill
#[utoipa::path(
    post,
    path = "/v1/index-artifacts/backfill",
    tag = "index-artifacts",
    request_body = dto::IndexArtifactBackfillRequest,
    responses((status = 200, description = "per-version outcomes and whether the scope is now complete", body = dto::IndexArtifactBackfillResponse))
)]
pub async fn backfill(
    axum::extract::State(state): axum::extract::State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
    crate::rest::ProblemJson(req): crate::rest::ProblemJson<dto::IndexArtifactBackfillRequest>,
) -> ApiResult<axum::Json<dto::IndexArtifactBackfillResponse>> {
    let ctx = crate::rest::auth_ctx(&state, &headers)?;
    ctx.require_rw()?;
    Ok(axum::Json(
        op_backfill_collection(&state, &ctx.tenant_id, &req.collection_id).await?,
    ))
}

// ---------------------------------------------------------------------------
// The reconciler task
// ---------------------------------------------------------------------------

/// How often this process reconciles its own interrupted builds. Bounded below
/// so a misconfiguration cannot turn the reconciler into a busy loop against
/// the catalog.
const MIN_RECONCILE_INTERVAL_SECS: u64 = 30;

async fn sweep_bounded_stages(
    pool: &sqlx::PgPool,
    node_id: &str,
    root: std::path::PathBuf,
) -> Result<usize> {
    munarium_retrieval::mirror::reclaim_bounded_stages(root, |id| async move {
        munarium_store_pg::attempts::retire_orphaned_direct_stage(pool, &id, node_id).await
    })
    .await
}

/// Start the interval reconciler for interrupted builds (§7.4).
///
/// Runs once at startup and then on an interval, because the case it exists for
/// is a process that died mid-publication: the successor must find that work
/// before its lease lapses, and waiting a full interval to look would waste most
/// of the window.
///
/// Only in modes that build. In `postgres` mode nothing writes an attempt row,
/// so a reconciler would be a timer that queries an empty table forever.
pub(crate) fn spawn_reconciler(
    workers: &crate::lifecycle::Workers,
    pool: sqlx::PgPool,
    config: &crate::config::Config,
    metrics: Arc<crate::metrics::Metrics>,
) {
    let secs = std::env::var("MUNARIUM_DATASTORE_RECONCILE_INTERVAL_SECS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(60)
        .max(MIN_RECONCILE_INTERVAL_SECS);

    let node_id = config.instance_id.clone();
    let source = config.source_store.clone();
    workers.start(async move {
        loop {
            // A pre-seal crash has no tenant in the sealed-attempt list.
            // Sweep this deployment's root independently, even with no sealed work.
            if let Ok(root) = staging_root() {
                match sweep_bounded_stages(&pool, &node_id, root).await {
                    Ok(0) => {}
                    Ok(reclaimed) => tracing::info!(reclaimed, "reclaimed bounded build staging"),
                    Err(e) => tracing::warn!(error = %e, "bounded staging reclamation failed"),
                }
            }
            match munarium_store_pg::attempts::tenants_with_sealed_attempts(&pool, &node_id).await {
                Ok(tenants) => {
                    for tenant in tenants {
                        match mirror_context(&pool, &source, &node_id, &metrics, &tenant) {
                            Ok(ctx) => {
                                match munarium_retrieval::mirror::reconcile_attempts(&ctx).await {
                                    Ok(r) if r == Default::default() => {}
                                    Ok(r) => tracing::info!(
                                        resumed = r.resumed,
                                        abandoned = r.abandoned,
                                        expired = r.expired,
                                        left_alone = r.left_alone,
                                        "build reconciler"
                                    ),
                                    Err(e) => {
                                        tracing::warn!(error = %e, "build reconciliation failed")
                                    }
                                }
                            }
                            // A tenant whose context cannot be built (no
                            // staging root, no artifact store) is a
                            // configuration problem, not a per-tenant one, and
                            // it will be the same next tick. Warn and continue
                            // rather than stopping the sweep for everyone.
                            Err(e) => tracing::warn!(error = %e, "no build context for a tenant"),
                        }
                    }
                }
                Err(e) => tracing::warn!(error = %e, "could not list interrupted builds"),
            }
            tokio::time::sleep(std::time::Duration::from_secs(secs)).await;
        }
    });
    tracing::info!(interval_secs = secs, "build reconciler enabled");
}

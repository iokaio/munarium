// SPDX-License-Identifier: Apache-2.0
//! In-Postgres hybrid retrieval. `munarium-retrieval` coordinates it with the
//! datastore engine.
//!
//! - A source is identified by its LOGICAL PATH (the caller's filename), and
//!   its bytes live at that path in a `SourceStore` (Azure Blob in
//!   production, Postgres offline). The content hash is verified before
//!   commit and travels with the source as INTEGRITY, not identity — so the
//!   same bytes staged at two paths are two independently bindable sources.
//! - The chunker is deterministic and versioned (`para@1`: blank-line
//!   paragraphs packed to max_chars).
//! - The default embedder is `local-hash@1`: deterministic 256-dim feature
//!   hashing, L2-normalized — the whole pipeline runs keyless; a tenant's
//!   BYOK embedding provider swaps in per index build and is named in
//!   the manifest either way.
//! - index_version = hash(shape_ref, chunker, embedder, sorted source set);
//!   builds are side-by-side and immutable; cutover is the `active` flip;
//!   old versions keep resolving so past envelopes stay verifiable.
//! - Hybrid ranking: reciprocal rank fusion over the lexical and vector
//!   candidate lists (k configurable per shape, default 60).

// Production code returns typed errors instead of panicking; tests are exempt.
// The policy, its two exemptions and the per-site record are in
// server/docs/panic-boundaries.md (P15/R32).
#![cfg_attr(
    not(test),
    deny(
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::panic,
        clippy::unreachable,
        clippy::todo,
        clippy::unimplemented
    )
)]

use munarium_core::docintel::DocumentIntelligence;
use munarium_core::retrieval::*;
use munarium_core::sources::{SourceContent, SourceKey, SourceStore};
use munarium_core::{KernelError, Result};
use munarium_store_pg::run_leases::RunLease;
use pgvector::Vector;
use sha2::Digest as _;
use sqlx::{PgPool, Postgres, Row, Transaction};
use std::sync::Arc;

use index_build_metrics::{IndexBuildKind, IndexBuildObserver, IndexBuildPhase, IndexBuildTimer};

/// What a finished shape build may change besides its own version.
#[derive(Clone, Copy, PartialEq, Eq)]
enum AfterBuild {
    Activate,
    /// Runbooks activate at a later step but refresh the watermark here.
    Refresh,
    KeepServing,
}

/// Borrowed by the facade when activation is part of a larger decision.
pub type ActivationTransaction<'a> = sqlx::Transaction<'a, sqlx::Postgres>;

mod carried;
pub mod changed_rows;
mod collection_retention;
mod collections;
pub mod decisions;
pub mod direct;
pub mod export;
mod extraction_cache;
mod fill;
pub use extraction_cache::cache_reservation;
mod filter_sources;
pub mod in_parts;
mod passages;
mod search_waits;
mod shape_activation;
pub use filter_sources::{DocumentDates, FilterSource, SourceFilter};
pub use search_waits::Scope;
pub mod index_build_metrics;
pub mod provenance;
pub mod required;
pub mod semantic;
pub use collections::{
    expand_query, lexical_text, merge_hits, merge_hits_weighted, number_query_digits,
    pairs_tsquery, select_collection_indices, tsquery_lexemes, word_tokens, ListedCollection,
};
// Re-exported so this crate's public surface is unchanged by the move into
// munarium-core. Call sites are migrated to the core path deliberately, not by
// a compile error; when none remain, this line goes.
pub use munarium_core::retrieval::{
    CollectionInfo, CollectionSearchResult, ContentDemotionRule, MergeWeights, QueryExpansionRule,
    SearchParams, SourceInfo,
};
// Re-exported so this crate's surface is unchanged by the move. PgSourceStore
// is a STORAGE backend and now lives with the other ones; PgRetrieval::new
// still defaults to it so tests and `docker compose up` need no object store.
/// The cancellation a queued build hands to [`PgRetrieval::extract_collection_prepared_stoppable`].
pub use munarium_extract::Cancellation;
pub use munarium_store_pg::PgSourceStore;

pub const CHUNKER_VERSION: &str = "para@2";
pub const EXACT_CHUNKER_VERSION: &str = munarium_shapes::EXACT_SPAN_CHUNKER;
pub const REUSE_RECIPE_VERSION: &str = "reuse@1";
/// What an exact build records about the place of a text in its file. Since
/// version 5 this includes rectangles of PDF lines and saved Word pages.
const LOCATED_VERSION: &str = "located@5";
const PREVIOUS_LOCATED_VERSION: &str = "located@4";
pub const LOCAL_EMBEDDER: &str = "local-hash@1";
pub const EMBED_DIMS: usize = 256;

/// The connection for a statement of a search; see
/// [`munarium_store_pg::search_deadline`].
impl PgRetrieval {
    pub(crate) async fn reader(&self) -> Result<munarium_store_pg::search_deadline::Reader> {
        munarium_store_pg::search_deadline::reader(&self.pool)
            .await
            .map_err(storage_err)
    }
}

pub(crate) fn storage_err(e: sqlx::Error) -> KernelError {
    munarium_store_pg::source_retention::storage_or_denied(e)
}

fn pg_watermark(value: u64) -> Result<i64> {
    i64::try_from(value)
        .map_err(|_| KernelError::Storage("watermark_seq exceeds PostgreSQL BIGINT".into()))
}

/// Per-leg candidate pool of the legacy shape-scoped hybrid search. Named so
/// the coordinator's execution disclosure (R1) reports the pool that ran.
pub const LEGACY_CANDIDATE_N: i64 = 50;

fn read_watermark(value: i64) -> Result<u64> {
    u64::try_from(value)
        .map_err(|_| KernelError::Storage("negative PostgreSQL watermark_seq".into()))
}

/// Reciprocal rank fusion over the lexical and vector candidate rows (each
/// row: chunk_id, source_id, source_hash, text). Shared by the legacy
/// shape-scoped search and the collection search; deterministic tie-break
/// on chunk_id.
///
/// `source_path` is left empty here and filled in by the caller, which is the
/// only layer that can resolve ids to paths.
#[allow(clippy::type_complexity)]
pub(crate) fn rrf_fuse(
    lexical: &[sqlx::postgres::PgRow],
    vector: &[sqlx::postgres::PgRow],
    k: f64,
) -> Vec<SearchHit> {
    #[derive(Default)]
    struct Acc {
        score: f64,
        lexical_rank: Option<u32>,
        vector_rank: Option<u32>,
        lexical_score: Option<f64>,
        vector_distance: Option<f64>,
        source_id: String,
        source_hash: String,
        text: String,
    }
    let mut fused: std::collections::HashMap<String, Acc> = std::collections::HashMap::new();
    let seed = |row: &sqlx::postgres::PgRow| -> Acc {
        Acc {
            source_id: row.get("source_id"),
            source_hash: row.get("source_hash"),
            text: row.get("text"),
            ..Acc::default()
        }
    };
    for (rank, row) in lexical.iter().enumerate() {
        let id: String = row.get("chunk_id");
        let entry = fused.entry(id).or_insert_with(|| seed(row));
        entry.score += 1.0 / (k + rank as f64 + 1.0);
        entry.lexical_rank = Some(rank as u32 + 1);
        entry.lexical_score = Some(row.get::<f32, _>("rank") as f64);
    }
    for (rank, row) in vector.iter().enumerate() {
        let id: String = row.get("chunk_id");
        let entry = fused.entry(id).or_insert_with(|| seed(row));
        entry.score += 1.0 / (k + rank as f64 + 1.0);
        entry.vector_rank = Some(rank as u32 + 1);
        entry.vector_distance = Some(row.get::<f64, _>("distance"));
    }
    let mut hits: Vec<SearchHit> = fused
        .into_iter()
        .map(|(chunk_id, acc)| SearchHit {
            chunk_id,
            source_id: acc.source_id,
            source_path: String::new(),
            source_content_hash: acc.source_hash,
            text: acc.text,
            score: acc.score,
            lexical_rank: acc.lexical_rank,
            vector_rank: acc.vector_rank,
            lexical_score: acc.lexical_score,
            vector_distance: acc.vector_distance,
            metadata: None,
        })
        .collect();
    hits.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(a.chunk_id.cmp(&b.chunk_id))
    });
    hits
}

// ---------------------------------------------------------------------------
// deterministic chunker + local embedder
// ---------------------------------------------------------------------------

/// `para@1`: split on blank lines, pack consecutive paragraphs up to
/// max_chars. Same bytes -> same chunks.
pub fn chunk_text(text: &str, max_chars: usize) -> Vec<String> {
    let mut chunks: Vec<String> = Vec::new();
    let mut current = String::new();
    for para in text.split("\n\n").map(str::trim).filter(|p| !p.is_empty()) {
        if !current.is_empty() && current.len() + para.len() + 2 > max_chars {
            chunks.push(std::mem::take(&mut current));
        }
        if !current.is_empty() {
            current.push_str("\n\n");
        }
        current.push_str(para);
        while current.len() > max_chars {
            let mut split_at = current
                .char_indices()
                .take_while(|(i, _)| *i <= max_chars)
                .last()
                .map(|(i, _)| i)
                .unwrap_or(current.len());
            if split_at == 0 {
                // Forward-progress guarantee: max_chars is smaller than the
                // first character (max_chars 0, or 1 with a multi-byte lead).
                // Take exactly one character — without this the loop pushed
                // empty chunks forever.
                split_at = current
                    .chars()
                    .next()
                    .map(char::len_utf8)
                    .unwrap_or(current.len());
            }
            let rest = current.split_off(split_at);
            chunks.push(std::mem::take(&mut current));
            current = rest;
        }
    }
    if !current.is_empty() {
        chunks.push(current);
    }
    chunks
}

/// `local-hash@1`: deterministic bag-of-tokens feature hashing into 256 dims,
/// L2-normalized. Not semantically deep — deterministic and keyless, which is
/// what conformance and offline demos need.
pub fn local_embed(text: &str) -> Vec<f32> {
    let mut v = vec![0f32; EMBED_DIMS];
    for token in text.to_lowercase().split(|c: char| !c.is_alphanumeric()) {
        if token.is_empty() {
            continue;
        }
        let h = sha2::Sha256::digest(token.as_bytes());
        let idx = (u16::from_be_bytes([h[0], h[1]]) as usize) % EMBED_DIMS;
        let sign = if h[2] & 1 == 0 { 1.0 } else { -1.0 };
        v[idx] += sign;
    }
    let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    if norm > 0.0 {
        for x in &mut v {
            *x /= norm;
        }
    }
    v
}

// ---------------------------------------------------------------------------
// deferred documents (R3/B4)
// ---------------------------------------------------------------------------

/// The error a build returns when the isolated PDF profile deferred one of
/// its documents and `MUNARIUM_PDF_EXTRACTION_DEFERRED=fail`. It names no
/// source, path or content.
pub const DEFERRED_BUILD_MESSAGE: &str =
    "isolated PDF extraction deferred a document (no extraction slot within the \
     queue wait) and MUNARIUM_PDF_EXTRACTION_DEFERRED=fail; the build committed \
     nothing; retry when extraction load allows";

/// The manifest member listing the sources a recipe-hash (`idx-`) version
/// skipped as deferred. Present only when a build skipped one.
pub const DEFERRED_SOURCES_MEMBER: &str = "deferred_sources";

/// Applies the isolated profile's deferred-document policy across one build.
///
/// `Skip` (the default) collects deferred documents; the build continues
/// without them, each is recorded `deferred` on its source, and
/// [`finish`](Self::finish) logs how many were skipped. `Fail` refuses the
/// build at the first deferred document, before anything is committed.
///
/// The failure is `ExtractionDeferred`. The caller may retry the build after
/// extraction capacity returns. Queued jobs record `extraction_deferred`.
#[derive(Debug)]
pub(crate) struct DeferredDocuments {
    policy: munarium_extract::DeferredPolicy,
    skipped: Vec<String>,
}

impl DeferredDocuments {
    pub(crate) fn new(policy: munarium_extract::IsolatedPdfPolicy) -> Self {
        Self {
            policy: policy.deferred,
            skipped: Vec::new(),
        }
    }

    /// Observe one source's extraction.
    pub(crate) fn observe(
        &mut self,
        source_id: &str,
        extracted: &munarium_extract::Extracted,
    ) -> Result<()> {
        if extracted.failure != Some(munarium_extract::FailureClass::Deferred) {
            return Ok(());
        }
        match self.policy {
            munarium_extract::DeferredPolicy::Skip => {
                self.skipped.push(source_id.to_string());
                Ok(())
            }
            munarium_extract::DeferredPolicy::Fail => Err(KernelError::ExtractionDeferred(
                DEFERRED_BUILD_MESSAGE.to_string(),
            )),
        }
    }

    /// The deferred sources the build skipped, in build order.
    pub(crate) fn skipped(&self) -> &[String] {
        &self.skipped
    }

    /// Log the skipped documents. Counts only: no source, path or content.
    pub(crate) fn finish(&self, tenant_id: &str, scope: &str) {
        if !self.skipped.is_empty() {
            tracing::warn!(
                tenant = %tenant_id,
                scope = %scope,
                deferred = self.skipped.len(),
                "build skipped {} deferred document(s): extraction capacity unavailable; \
                 each is recorded `deferred` on its source and a \
                 rebuild picks it up (MUNARIUM_PDF_EXTRACTION_DEFERRED=skip)",
                self.skipped.len()
            );
        }
    }
}

/// Whether a recipe-hash version's manifest records skipped deferred
/// sources. Such a version does not satisfy a rebuild of the same inputs.
pub(crate) fn manifest_skipped_deferred(manifest: &serde_json::Value) -> bool {
    manifest
        .get(DEFERRED_SOURCES_MEMBER)
        .and_then(|v| v.as_array())
        .is_some_and(|a| !a.is_empty())
}

/// The recipe-hash version id for `identity`.
pub(crate) fn recipe_version_id(identity: &str) -> String {
    format!(
        "idx-{}",
        &hex::encode(sha2::Sha256::digest(identity.as_bytes()))[..16]
    )
}

// ---------------------------------------------------------------------------
// the backend
// ---------------------------------------------------------------------------

/// What a build says about one source, written at the end of the build.
pub(crate) struct SourceState<'a> {
    source_id: &'a str,
    content_hash: &'a str,
    status: &'static str,
    method: &'static str,
}

/// What one upload did to its path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredSource {
    pub source_id: String,
    pub content_hash: String,
    /// The path already held these bytes with this document date.
    pub existed: bool,
    /// The path had a document date and this upload stated none.
    pub date_removed: bool,
}

/// Cheap to clone (a pool handle, a tenant id, two `Arc`s): the session
/// plane fans one out per collection to search concurrently (2026-08-25).
#[derive(Clone)]
pub struct PgRetrieval {
    pub(crate) pool: PgPool,
    pub(crate) replicas: Option<Arc<munarium_store_pg::position::ReplicaReads>>,
    pub(crate) tenant_id: String,
    /// Where document bytes live. Defaults to the Postgres backend so tests
    /// and `docker compose up` need no object store; the server swaps in
    /// an `munarium-store-objects` backend (Azure/S3/GCS/file) from config.
    pub(crate) sources: Arc<dyn SourceStore>,
    /// Turns DOCX/PDF bytes into text at index time.
    pub(crate) extractors: Arc<munarium_extract::ExtractorRegistry>,
    /// Optional escalation for documents local extraction cannot read.
    /// None is the default and a complete configuration.
    pub(crate) doc_intel: Option<Arc<dyn DocumentIntelligence>>,
    direct_guard: Option<Arc<dyn direct::DirectBuildGuard>>,
    extraction_budget: Option<munarium_extract::ExtractionMemory>,
    pub(crate) index_build_observer: Option<Arc<dyn IndexBuildObserver>>,
    exact_max_chars: Option<usize>,
    extraction_reuse: bool,
    cache_defaults: Option<bool>,
    worker_defaults: Option<bool>,
    /// Passages from which a new version stores only its changes.
    changed_rows_from: Option<u64>,
    passages_in_parts_from: Option<u64>,
}

impl PgRetrieval {
    /// Postgres-backed bytes — the offline default.
    pub fn new(pool: PgPool, tenant_id: &str) -> Self {
        let sources = Arc::new(PgSourceStore::new(pool.clone()));
        Self::with_source_store(pool, tenant_id, sources)
    }

    /// Bytes in the given store (an `munarium-store-objects` backend in production).
    pub fn with_source_store(pool: PgPool, tenant_id: &str, sources: Arc<dyn SourceStore>) -> Self {
        let sources = Arc::new(munarium_store_pg::source_retention::GuardedSources::new(
            pool.clone(),
            sources,
        ));
        Self {
            pool,
            replicas: None,
            tenant_id: tenant_id.to_string(),
            sources,
            extractors: Arc::new(munarium_extract::ExtractorRegistry::new()),
            doc_intel: None,
            direct_guard: None,
            extraction_budget: None,
            index_build_observer: None,
            exact_max_chars: None,
            extraction_reuse: false,
            cache_defaults: None,
            worker_defaults: None,
            changed_rows_from: None,
            passages_in_parts_from: None,
        }
    }

    pub fn with_replica_reads(
        mut self,
        reads: Arc<munarium_store_pg::position::ReplicaReads>,
    ) -> Self {
        self.replicas = Some(reads);
        self
    }

    /// Attach a document-intelligence provider. Without one the pipeline is
    /// complete: local extraction still runs, and documents it cannot read
    /// are recorded `empty` rather than silently contributing nothing.
    pub fn with_doc_intel(mut self, provider: Option<Arc<dyn DocumentIntelligence>>) -> Self {
        self.doc_intel = provider;
        self
    }

    /// Use this extractor registry instead of the v1.4 default. The server
    /// shares one registry across tenants, so the isolated PDF profile's
    /// concurrency cap is per process rather than per handle.
    pub fn with_extractors(mut self, extractors: Arc<munarium_extract::ExtractorRegistry>) -> Self {
        self.extractors = extractors;
        self
    }

    /// Reserve working memory in the process pool shared by all tenants.
    /// The blocking task owns the reservation even if its caller is dropped.
    pub fn with_extraction_budget<G: Send + 'static>(
        mut self,
        reserve: impl Fn(usize) -> std::result::Result<G, String> + Send + Sync + 'static,
    ) -> Self {
        self.extraction_budget = Some(munarium_extract::ExtractionMemory::new(
            usize::MAX,
            move |size, _| reserve(size),
        ));
        self
    }

    pub fn with_extraction_pool(mut self, pool: munarium_extract::ExtractionMemory) -> Self {
        self.extraction_budget = Some(pool);
        self
    }

    /// Keep one process reservation for this attempt and all its workers.
    pub fn with_direct_guard(mut self, guard: Arc<dyn direct::DirectBuildGuard>) -> Self {
        self.direct_guard = Some(guard);
        self
    }

    /// Observe ordinary and shape build attempts, including early failures and cancellation.
    pub fn with_index_build_observer(mut self, observer: Arc<dyn IndexBuildObserver>) -> Self {
        self.index_build_observer = Some(observer);
        self
    }

    /// Start opt-in telemetry for a coordinated PostgreSQL-backed build.
    pub fn index_build_timer(&self, kind: IndexBuildKind) -> IndexBuildTimer<'_> {
        IndexBuildTimer::start(self.index_build_observer.as_deref(), kind)
    }

    /// Select the exact-span recipe for this build handle. The limit is
    /// stored with the profile so a direct BuildSpec can bind it before commit.
    pub fn with_exact_spans(mut self, max_chars: usize) -> Self {
        self.exact_max_chars = Some(max_chars);
        self
    }

    /// Guard synchronous builds with Server's running worker profile.
    pub fn with_worker_defaults(mut self, running: bool) -> Self {
        self.worker_defaults = Some(running);
        self
    }

    /// Share Server's startup snapshot of the operator's cache decision.
    /// Standalone callers read the database setting when reuse is enabled.
    pub fn with_cache_defaults(mut self, larger_cache: bool) -> Self {
        self.cache_defaults = Some(larger_cache);
        self
    }

    /// Enroll this build handle in the complete, versioned IX-2 recipe.
    pub fn with_extraction_reuse(mut self, enabled: bool) -> Self {
        self.extraction_reuse = enabled;
        self
    }

    pub fn extraction_reuse_enabled(&self) -> bool {
        self.extraction_reuse
    }

    pub fn chunker_version(&self) -> &'static str {
        if self.exact_max_chars.is_some() {
            EXACT_CHUNKER_VERSION
        } else {
            CHUNKER_VERSION
        }
    }

    fn chunk_limit(&self, legacy_limit: usize) -> usize {
        self.exact_max_chars.unwrap_or(legacy_limit)
    }

    fn index_recipe_sources(&self, legacy: &[String], sources: &[sqlx::postgres::PgRow]) -> String {
        if self.exact_max_chars.is_none() && !self.extraction_reuse {
            return legacy.join(",");
        }
        let snapshot: Vec<_> = sources
            .iter()
            .map(|row| {
                [
                    row.get::<&str, _>("source_id"),
                    row.get("content_hash"),
                    row.get("filename"),
                    row.get("media_type"),
                ]
            })
            .collect();
        hex::encode(sha2::Sha256::digest(
            serde_json::json!(snapshot).to_string().as_bytes(),
        ))
    }

    fn assert_build_bytes(&self, bytes: &[u8], hash: &str) -> Result<()> {
        if (self.exact_max_chars.is_some() || self.extraction_reuse)
            && hex::encode(sha2::Sha256::digest(bytes)) != hash
        {
            self.observe_cache(index_build_metrics::ExtractionCacheReason::HashMismatch);
            return Err(KernelError::Storage(
                "fetched source differs from the index snapshot".into(),
            ));
        }
        Ok(())
    }

    pub fn source_store(&self) -> &Arc<dyn SourceStore> {
        &self.sources
    }

    pub async fn assert_sources_readable(&self, ids: &[String]) -> Result<()> {
        munarium_store_pg::source_retention::assert_sources(&self.pool, &self.tenant_id, ids).await
    }

    pub async fn assert_scope_readable(&self, kind: &str, id: &str) -> Result<()> {
        munarium_store_pg::source_retention::assert_scope(
            &mut *self.reader().await?,
            &self.tenant_id,
            kind,
            id,
        )
        .await
    }

    /// The extractor-set version, which joins the index identity so an
    /// extractor improvement forces a rebuild instead of serving stale text.
    pub fn extractor_version(&self) -> String {
        let registry = self.extractors.version();
        match self.exact_max_chars {
            Some(max_chars) => {
                format!(
                    "{registry}|{LOCATED_VERSION}|{EXACT_CHUNKER_VERSION}|max_chars={max_chars}"
                )
            }
            None => registry,
        }
    }

    /// Digest of configuration shared by all extraction descriptors in this build.
    pub fn extraction_profile_sha256(&self) -> String {
        self.extraction_profile(self.exact_max_chars.map(|_| LOCATED_VERSION))
    }

    fn extraction_profile(&self, located: Option<&str>) -> String {
        let policy = self.extractors.isolated_policy();
        let profile = serde_json::json!([
            munarium_extract::EXTRACTOR_SET_VERSION,
            located,
            self.extractors.reuse_extractors(),
            self.extractors.reuse_workbook_worker(),
            policy.deferred.as_str(),
            policy.escalate_over_budget,
            self.doc_intel
                .as_ref()
                .map(|provider| provider.recipe_identity()),
        ]);
        hex::encode(sha2::Sha256::digest(profile.to_string()))
    }

    fn bind_reuse_recipe(
        &self,
        identity: &mut String,
        manifest: &mut serde_json::Value,
        max_chars: usize,
    ) {
        if self.extraction_reuse {
            let profile = self.extraction_profile_sha256();
            identity.push_str(&format!(
                "|{REUSE_RECIPE_VERSION}|max_chars={max_chars}|{profile}"
            ));
            manifest["recipe"] = serde_json::json!(REUSE_RECIPE_VERSION);
            manifest["extraction_profile_sha256"] = serde_json::json!(profile);
        }
    }

    /// Extract a source's text, escalating to the document-intelligence
    /// provider when local extraction found nothing usable.
    ///
    /// The order is deliberate and is the cost control: local extractors are
    /// free and run on everything; the paid provider is reached only for
    /// documents that produced no text — a scan, or a PDF whose page images
    /// use an encoding no pure-Rust decoder handles. A provider failure is
    /// logged and the local (empty) result stands, so an outage at the vendor
    /// degrades the index rather than failing the build.
    pub(crate) async fn extract_source(
        &self,
        media_type: &str,
        bytes: &[u8],
    ) -> munarium_extract::Extracted {
        self.extract_index_source(media_type, "", Arc::new(bytes.to_vec()), None, false)
            .await
            .extracted
    }

    /// [`extract_source`](Self::extract_source) that also stops when `stop`
    /// is cancelled (ClearView R6 with R3). A queued build passes the
    /// cancellation its job's stop signal sets, so a cancel or lost lease
    /// kills and reaps an isolated PDF child at once instead of waiting for
    /// it to finish. The in-process v1.4 extractors cannot be interrupted
    /// and ignore it.
    async fn extract_index_source(
        &self,
        media_type: &str,
        path: &str,
        bytes: Arc<Vec<u8>>,
        stop: Option<&munarium_extract::Cancellation>,
        exact: bool,
    ) -> munarium_extract::Located {
        use munarium_extract::{Extracted, Located};
        // Local extraction is synchronous CPU work — a PDF parse with no time
        // bound, a DOCX inflate and XML walk — and it ran on the async worker
        // that also serves /readyz, heartbeats and every other request on
        // this replica. The blocking task and provider share the same
        // source allocation, including during the admission wait.
        //
        // A blocking task cannot be cancelled, but the isolated PDF profile
        // (R3/B4) can stop its child: dropping this future drops the guard,
        // which cancels, and the child is killed and reaped. The in-process
        // extractors check the flag between pages or XML events.
        //
        // The per-source cancellation is a child of `stop`, so the drop guard
        // ends only this source while a job stop ends every source.
        let cancel = stop
            .map(munarium_extract::Cancellation::child)
            .unwrap_or_default();
        let _cancel_on_drop = cancel.guard();
        let extractors = Arc::clone(&self.extractors);
        let media = media_type.to_string();
        let path = path.to_string();
        let memory = self.extraction_budget.clone();
        let owned = Arc::clone(&bytes);
        let guard = self.direct_guard.clone();
        let local = match tokio::task::spawn_blocking(move || {
            let _guard = guard;
            if exact {
                extractors.extract_located_with_memory(
                    &media,
                    &path,
                    &owned,
                    &cancel,
                    memory.as_ref(),
                )
            } else {
                Located::unknown(extractors.extract_with_memory(
                    &media,
                    &owned,
                    &cancel,
                    memory.as_ref(),
                ))
            }
        })
        .await
        {
            Ok(extracted) => extracted,
            // A panic inside an extractor is a failed document, not a failed
            // build — the same rule `ExtractorRegistry::extract` applies to
            // an extractor error.
            Err(e) => Located::unknown(Extracted::empty(
                munarium_extract::ExtractionMethod::Text,
                format!("extraction task failed: {e}"),
            )),
        };
        // v1.4's rule, unchanged for every v1.4 result: anything but `ok`
        // may escalate. The isolated profile never escalates a document it
        // deferred, a cancelled extraction or a broken child, and escalates
        // an over-budget document only when the policy enables it (off by
        // default) — see `Extracted::escalation_eligible`.
        let Some(provider) = &self.doc_intel else {
            return local;
        };
        if !provider.supports(media_type) {
            return local;
        }
        let policy = self.extractors.isolated_policy();
        if !local.extracted.escalation_eligible(&policy) {
            if let Some(munarium_extract::FailureClass::OverBudget(budget)) =
                local.extracted.failure
            {
                // The refusal names the bound; the note is the profile's own
                // text (sizes and limits), never document content.
                tracing::warn!(
                    tenant = %self.tenant_id,
                    provider = provider.id(),
                    budget = budget.as_str(),
                    note = local.extracted.note.as_deref().unwrap_or(""),
                    "over-budget document not escalated to document intelligence \
                     (MUNARIUM_PDF_EXTRACTION_ESCALATE_OVER_BUDGET=false)"
                );
            }
            return local;
        }
        match provider.analyze(media_type, &bytes).await {
            Ok(analyzed) if !analyzed.is_empty() => {
                tracing::info!(
                    provider = provider.id(),
                    pages = analyzed.pages_analyzed,
                    "document intelligence recovered text local extraction could not"
                );
                Located::unknown(Extracted {
                    text: analyzed.text,
                    status: munarium_extract::ExtractionStatus::Ok,
                    method: munarium_extract::ExtractionMethod::Ocr,
                    pages: Vec::new(),
                    layout: munarium_extract::Layout::None,
                    note: Some(analyzed.provider_fingerprint),
                    failure: None,
                })
            }
            Ok(analyzed) => {
                // The service read it and found nothing. That is an answer,
                // and a truer `empty` than the local one.
                tracing::info!(
                    provider = provider.id(),
                    pages = analyzed.pages_analyzed,
                    "document intelligence found no text either"
                );
                local
            }
            Err(e) => {
                tracing::warn!(
                    provider = provider.id(), error = %e,
                    "document intelligence failed; keeping the local result"
                );
                local
            }
        }
    }

    /// Wait until the memory for extraction has room for the whole of a large
    /// document, and keep that room as long as the result lives. The extractor
    /// reserves for its own work. Smaller documents are loaded as before.
    pub(crate) async fn room_for(
        &self,
        bytes: i64,
        stop: Option<&Cancellation>,
    ) -> std::result::Result<Option<Box<dyn Send>>, munarium_extract::Extracted> {
        let Some(memory) = self
            .extraction_budget
            .clone()
            .filter(|_| bytes as u64 > munarium_core::sources::POSTGRES_SOURCE_LIMIT)
        else {
            return Ok(None);
        };
        let bytes = usize::try_from(bytes).unwrap_or(usize::MAX);
        let method = munarium_extract::ExtractionMethod::Text;
        let stop = stop.cloned().unwrap_or_default();
        tokio::task::spawn_blocking(move || {
            memory.acquire(bytes, method, std::time::Duration::from_secs(120), &stop)
        })
        .await
        .unwrap_or_else(|e| {
            let reason = format!("waiting for extraction memory failed: {e}");
            Err(munarium_extract::Extracted::failed(
                method,
                munarium_extract::FailureClass::Deferred,
                reason,
            ))
        })
        .map(Some)
    }

    async fn extract_build_source(
        &self,
        media_type: &str,
        path: &str,
        bytes: Arc<Vec<u8>>,
        stop: Option<&Cancellation>,
        carried: Option<carried::CarriedSource<'_>>,
    ) -> Result<munarium_extract::Located> {
        if let Some(source) = carried {
            if let Some(text) = self.carried_service_text(&source).await? {
                return Ok(text);
            }
        }
        Ok(self
            .extract_index_source(
                media_type,
                path,
                bytes,
                stop,
                self.exact_max_chars.is_some(),
            )
            .await)
    }

    /// The id a recipe-hash (`idx-`) build of `identity` uses, and whether
    /// that version already exists (an existing complete version is reused,
    /// not rebuilt).
    ///
    /// The id is a hash of the build's inputs, computed before extraction,
    /// so a version that skipped deferred documents would otherwise satisfy
    /// every later rebuild of the same inputs and the documents would never
    /// be indexed. Such a version records them in its manifest
    /// ([`DEFERRED_SOURCES_MEMBER`]); a rebuild that finds one moves on to
    /// the next id in a deterministic chain (`identity|after-deferred:<id>`)
    /// and builds there. Versions stay append-only. Without a deferral, which
    /// only the isolated PDF profile produces, the first id is the v1.4 id.
    pub(crate) async fn resolve_recipe_version(&self, identity: &str) -> Result<(String, bool)> {
        let mut identity = identity.to_string();
        loop {
            let id = recipe_version_id(&identity);
            let manifest: Option<serde_json::Value> = sqlx::query_scalar(
                "SELECT manifest FROM index_versions WHERE tenant_id = $1 AND id = $2",
            )
            .bind(&self.tenant_id)
            .bind(&id)
            .fetch_optional(&self.pool)
            .await
            .map_err(storage_err)?;
            match manifest {
                None => return Ok((id, false)),
                Some(m) if manifest_skipped_deferred(&m) => {
                    identity = format!("{identity}|after-deferred:{id}");
                }
                Some(_) => return Ok((id, true)),
            }
        }
    }

    /// Record, inside the build's transaction, the deferred sources a
    /// recipe-hash build skipped. Nothing is written when none were.
    pub(crate) async fn record_deferred<'e, E>(
        &self,
        ex: E,
        index_id: &str,
        deferred: &DeferredDocuments,
    ) -> Result<()>
    where
        E: sqlx::Executor<'e, Database = sqlx::Postgres>,
    {
        if deferred.skipped().is_empty() {
            return Ok(());
        }
        sqlx::query(
            "UPDATE index_versions SET manifest = manifest || jsonb_build_object($3::text, $4::jsonb)
              WHERE tenant_id = $1 AND id = $2",
        )
        .bind(&self.tenant_id)
        .bind(index_id)
        .bind(DEFERRED_SOURCES_MEMBER)
        .bind(serde_json::json!(deferred.skipped()))
        .execute(ex)
        .await
        .map_err(storage_err)?;
        Ok(())
    }

    /// Note how a source's text was obtained. The status on the source row
    /// makes a document that silently contributed zero chunks — a scan with no
    /// text layer, a corrupt DOCX — findable rather than quietly absent.
    /// [`Self::write_extraction_states`] writes it at the end of the build.
    pub(crate) fn note_extraction<'a>(
        &self,
        source_id: &'a str,
        content_hash: &'a str,
        extracted: &munarium_extract::Extracted,
    ) -> SourceState<'a> {
        if extracted.status != munarium_extract::ExtractionStatus::Ok {
            tracing::warn!(
                tenant = %self.tenant_id, source = %source_id,
                status = extracted.status_label(),
                class = extracted.failure.map(|f| f.as_str()).unwrap_or(""),
                note = extracted.note.as_deref().unwrap_or(""),
                "source produced no indexable text"
            );
        }
        SourceState {
            source_id,
            content_hash,
            // v1.4 values for every v1.4 result; the isolated profile adds
            // `over_budget`, `deferred` and `cancelled`.
            status: extracted.status_label(),
            method: extracted.method.as_str(),
        }
    }

    /// Write the states of a build on its own transaction, so that a build that
    /// rolls back leaves none. The rows are locked from here to the commit: this
    /// is the last step of a build, so that no upload waits while it reads
    /// documents. `states` are in the order of their IDs, and so are the locks.
    /// A source whose content has changed since it was read keeps no state. The
    /// result is the number of rows written.
    pub(crate) async fn write_extraction_states(
        &self,
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        states: &[SourceState<'_>],
    ) -> Result<usize> {
        let mut written = 0;
        for batch in states.chunks(1000) {
            let ids: Vec<&str> = batch.iter().map(|s| s.source_id).collect();
            sqlx::query(
                "SELECT FROM sources WHERE tenant_id = $1 AND source_id = ANY($2)
                  ORDER BY source_id FOR NO KEY UPDATE",
            )
            .bind(&self.tenant_id)
            .bind(&ids)
            .execute(&mut **tx)
            .await
            .map_err(storage_err)?;
            written += sqlx::query(
                "UPDATE sources s SET extraction_status = u.status, extraction_method = u.method
                   FROM unnest($2::text[], $3::text[], $4::text[], $5::text[])
                        u(source_id, content_hash, status, method)
                  WHERE s.tenant_id = $1 AND s.source_id = u.source_id
                    AND s.content_hash = u.content_hash",
            )
            .bind(&self.tenant_id)
            .bind(&ids)
            .bind(batch.iter().map(|s| s.content_hash).collect::<Vec<_>>())
            .bind(batch.iter().map(|s| s.status).collect::<Vec<_>>())
            .bind(batch.iter().map(|s| s.method).collect::<Vec<_>>())
            .execute(&mut **tx)
            .await
            .map_err(storage_err)?
            .rows_affected() as usize;
        }
        Ok(written)
    }

    pub fn pool(&self) -> &PgPool {
        &self.pool
    }

    /// Put a source at its logical path.
    ///
    /// Identity is `(tenant, filename)`. The declared hash is verified before
    /// commit (integrity), but it is NOT the key: the same bytes at two paths
    /// are two sources, because collections bind by path prefix and each must
    /// be bindable and retirable on its own.
    ///
    /// Returns `(source_id, content_hash, existed)`. `existed` is true only
    /// when this exact path already held these exact bytes — a genuine
    /// idempotent replay. Re-putting a path with NEW bytes updates it in place
    /// and reports `existed: false`, because a rebuild is now owed.
    pub async fn put_source(
        &self,
        declared_sha256: &str,
        media_type: &str,
        filename: &str,
        shape_ref: Option<&str>,
        bytes: &[u8],
    ) -> Result<(String, String, bool)> {
        let stored = self
            .put_dated_source(
                declared_sha256,
                media_type,
                filename,
                shape_ref,
                None,
                bytes,
            )
            .await?;
        Ok((stored.source_id, stored.content_hash, stored.existed))
    }

    /// As `put_source`, with the calendar date that the caller states for the
    /// document. Every upload states all metadata of its path: without a date
    /// it removes an earlier one and says so. The same bytes with another date
    /// are a change, because an index version keeps the date it was built with.
    pub async fn put_dated_source(
        &self,
        declared_sha256: &str,
        media_type: &str,
        filename: &str,
        shape_ref: Option<&str>,
        document_date: Option<&str>,
        bytes: &[u8],
    ) -> Result<StoredSource> {
        self.put_source_content(
            declared_sha256,
            media_type,
            filename,
            shape_ref,
            document_date,
            SourceContent::Bytes(bytes),
        )
        .await
    }

    /// As `put_dated_source`, also for content that stays in a file.
    pub async fn put_source_content(
        &self,
        declared_sha256: &str,
        media_type: &str,
        filename: &str,
        shape_ref: Option<&str>,
        document_date: Option<&str>,
        content: SourceContent<'_>,
    ) -> Result<StoredSource> {
        munarium_store_pg::original_writers::run(
            Some(&self.pool),
            Self::put_admitted_source(
                self,
                declared_sha256,
                media_type,
                filename,
                shape_ref,
                document_date,
                content,
            ),
        )
        .await
    }

    async fn put_admitted_source(
        &self,
        declared_sha256: &str,
        media_type: &str,
        filename: &str,
        shape_ref: Option<&str>,
        document_date: Option<&str>,
        content: SourceContent<'_>,
    ) -> Result<StoredSource> {
        munarium_core::sources::validate_document_date(document_date)?;
        let (size, actual) = (content.size(), content.sha256());
        if !declared_sha256.is_empty() && declared_sha256.to_lowercase() != actual {
            return Err(KernelError::InvalidInput(format!(
                "declared sha256 {declared_sha256} does not match content {actual}"
            )));
        }
        // The reserved evidence keyspace. Sealed artifacts share this
        // object store, so a document at `evidence/...` could collide with an
        // artifact's blob — and, far worse, could tempt a reader into inferring
        // authorization from the path. Authorization comes from the evidence
        // row, never from where the bytes sit; reserving the prefix is what
        // keeps that true rather than merely intended.
        //
        // This is the single chokepoint: REST `PUT /v1/sources`, the gRPC
        // `PutSource` stream and bulk intake all funnel through here.
        munarium_core::sources::refuse_reserved_document_path(filename)?;

        // Validates the path (traversal, absolute, drive-qualified, …) before
        // it can ever reach an object-store key.
        let key = SourceKey::new(&self.tenant_id, filename, &actual)?;
        let source_id = key.source_id();

        // Was this path already holding these bytes? Decided before the write
        // so the answer is about the caller's request, not the row we leave.
        let prior: Option<(String, Option<String>)> = sqlx::query_as(
            "SELECT content_hash, to_char(document_date, 'YYYY-MM-DD')
               FROM sources WHERE tenant_id = $1 AND source_id = $2",
        )
        .bind(&self.tenant_id)
        .bind(&source_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(storage_err)?;
        let existed = prior
            .as_ref()
            .is_some_and(|(hash, date)| *hash == actual && date.as_deref() == document_date);
        let date_removed =
            document_date.is_none() && prior.as_ref().is_some_and(|(_, date)| date.is_some());

        // Bytes first, metadata second. If the metadata write fails, an
        // orphaned blob is inert (nothing reads a source that has no row);
        // the reverse would leave a row pointing at bytes that never landed.
        let blob_uri = munarium_store_pg::quota::during(
            &self.pool,
            &self.tenant_id,
            size,
            content.store(self.sources.as_ref(), &key, media_type),
        )
        .await?;

        let metadata = sqlx::query(
            "INSERT INTO sources (tenant_id, source_id, filename, content_hash, media_type,
                                  shape_ref, blob_uri, storage_backend, bytes_len,
                                  document_date)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10::text::date)
             ON CONFLICT (tenant_id, source_id) DO UPDATE SET
                 content_hash      = EXCLUDED.content_hash,
                 media_type        = EXCLUDED.media_type,
                 shape_ref         = EXCLUDED.shape_ref,
                 blob_uri          = EXCLUDED.blob_uri,
                 storage_backend   = EXCLUDED.storage_backend,
                 bytes_len         = EXCLUDED.bytes_len,
                 document_date     = EXCLUDED.document_date,
                 -- new bytes at this path invalidate any prior extraction
                 extraction_status = NULL,
                 extraction_method = NULL",
        )
        .bind(&self.tenant_id)
        .bind(&source_id)
        .bind(filename)
        .bind(&actual)
        .bind(media_type)
        .bind(shape_ref)
        .bind(&blob_uri)
        .bind(self.sources.backend_id())
        .bind(size as i64)
        .bind(document_date);
        let mut tx = self.pool.begin().await.map_err(storage_err)?;
        munarium_store_pg::original_writers::pin(&mut tx).await?;
        if let Some(ticket) = munarium_store_pg::quota::current() {
            munarium_store_pg::quota::record(
                &mut tx,
                &self.tenant_id,
                "source",
                &source_id,
                &actual,
                size as i64,
                ticket,
            )
            .await?;
        }
        metadata.execute(&mut *tx).await.map_err(storage_err)?;
        tx.commit().await.map_err(storage_err)?;
        Ok(StoredSource {
            source_id,
            content_hash: actual,
            existed,
            date_removed,
        })
    }

    /// Metadata for one source — the answer to "where did this document
    /// go, and did it index?".
    pub async fn source_info(&self, source_id: &str) -> Result<SourceInfo> {
        self.assert_sources_readable(&[source_id.to_owned()])
            .await?;
        let row = sqlx::query(
            "SELECT source_id, filename, media_type, content_hash, bytes_len,
                    storage_backend, blob_uri, extraction_status, extraction_method,
                    to_char(document_date, 'YYYY-MM-DD') AS document_date,
                    created_at::text AS created_at_text
               FROM sources WHERE tenant_id = $1 AND source_id = $2",
        )
        .bind(&self.tenant_id)
        .bind(source_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(storage_err)?
        .ok_or_else(|| KernelError::NotFound {
            kind: "source",
            id: source_id.to_string(),
        })?;
        Ok(SourceInfo {
            source_id: row.get("source_id"),
            filename: row.get("filename"),
            media_type: row.get("media_type"),
            content_hash: row.get("content_hash"),
            bytes_len: u64::try_from(row.get::<i64, _>("bytes_len"))
                .map_err(|_| KernelError::Storage("negative PostgreSQL bytes_len".into()))?,
            storage_backend: row.get("storage_backend"),
            blob_uri: row.get("blob_uri"),
            extraction_status: row.get("extraction_status"),
            extraction_method: row.get("extraction_method"),
            document_date: row.get("document_date"),
            created_at: row.get("created_at_text"),
        })
    }

    /// Bounded text sample using the same extraction pipeline as indexing.
    pub async fn source_sample(
        &self,
        source_id: &str,
        characters: usize,
    ) -> Result<(String, String)> {
        let info = self.source_info(source_id).await?;
        let key = SourceKey::new(&self.tenant_id, &info.filename, &info.content_hash)?;
        let size = i64::try_from(info.bytes_len).unwrap_or(i64::MAX);
        let _room = self
            .room_for(size, None)
            .await
            .map_err(|refused| KernelError::Storage(refused.note.unwrap_or_default()))?;
        let bytes = self.source_store().get(&key).await?;
        if hex::encode(sha2::Sha256::digest(&bytes)) != info.content_hash {
            return Err(KernelError::Storage(
                "sample source integrity check failed".into(),
            ));
        }
        let extracted = self.extract_source(&info.media_type, &bytes).await;
        Ok((info.content_hash, sample_text(&extracted.text, characters)))
    }

    /// Source id → (current path, content hash), for provenance enrichment.
    /// These are current catalog values, never the provenance of a pinned index.
    pub async fn source_provenance(
        &self,
        source_ids: &[String],
    ) -> Result<std::collections::HashMap<String, (String, String)>> {
        if source_ids.is_empty() {
            return Ok(Default::default());
        }
        let rows = sqlx::query(
            "SELECT source_id, filename, content_hash FROM sources
              WHERE tenant_id = $1 AND source_id = ANY($2)",
        )
        .bind(&self.tenant_id)
        .bind(source_ids)
        .fetch_all(&self.pool)
        .await
        .map_err(storage_err)?;
        Ok(rows
            .into_iter()
            .map(|r| {
                (
                    r.get::<String, _>("source_id"),
                    (
                        r.get::<String, _>("filename"),
                        r.get::<String, _>("content_hash"),
                    ),
                )
            })
            .collect())
    }

    pub(crate) async fn source_paths(
        &self,
        source_ids: &[String],
    ) -> Result<std::collections::HashMap<String, String>> {
        if source_ids.is_empty() {
            return Ok(Default::default());
        }
        let rows: Vec<(String, String)> = sqlx::query_as(
            "SELECT source_id, filename FROM sources WHERE tenant_id = $1 AND source_id = ANY($2)",
        )
        .bind(&self.tenant_id)
        .bind(source_ids)
        .fetch_all(&mut *self.reader().await?)
        .await
        .map_err(storage_err)?;
        Ok(rows.into_iter().collect())
    }

    /// Fill each hit's `source_path` and build the envelope. One indexed
    /// lookup resolves every id at once. Shared by the legacy shape-scoped
    /// search and the collection search so both name sources identically.
    pub(crate) async fn envelope_for(
        &self,
        hits: &mut [SearchHit],
        index_version: String,
        watermark: u64,
    ) -> Result<ProvenanceEnvelope> {
        let mut ids: Vec<String> = hits.iter().map(|h| h.source_id.clone()).collect();
        ids.sort();
        ids.dedup();
        let paths = self.source_paths(&ids).await?;
        for hit in hits.iter_mut() {
            // A source deleted between index build and query has no path; the
            // id and hash still identify it, so report those rather than fail.
            hit.source_path = paths.get(&hit.source_id).cloned().unwrap_or_default();
        }
        self.enrich_chunk_provenance(&index_version, hits).await?;
        let mut source_paths: Vec<String> =
            hits.iter().map(|hit| hit.source_path.clone()).collect();
        source_paths.retain(|p| !p.is_empty());
        source_paths.sort();
        source_paths.dedup();
        let mut hashes: Vec<String> = hits.iter().map(|h| h.source_content_hash.clone()).collect();
        hashes.sort();
        hashes.dedup();
        Ok(ProvenanceEnvelope {
            chunk_ids: hits.iter().map(|h| h.chunk_id.clone()).collect(),
            source_ids: ids,
            source_paths,
            source_content_hashes: hashes,
            index_version,
            event_watermark: watermark,
            provider_fingerprint: Some(format!("local/{LOCAL_EMBEDDER}/{EMBED_DIMS}")),
        })
    }

    /// Deterministic verification of a built index: it has chunks, and a
    /// self-query over the first chunk's leading words retrieves something.
    pub async fn verify_index(&self, index_id: &str) -> Result<serde_json::Value> {
        let count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM index_chunks WHERE tenant_id = $1 AND index_version_id = $2",
        )
        .bind(&self.tenant_id)
        .bind(index_id)
        .fetch_one(&self.pool)
        .await
        .map_err(storage_err)?;
        if count == 0 {
            return Err(KernelError::InvalidInput(format!(
                "index {index_id} has zero chunks"
            )));
        }
        let first: String = sqlx::query_scalar(
            "SELECT text FROM index_chunks
              WHERE tenant_id = $1 AND index_version_id = $2
              ORDER BY chunk_id LIMIT 1",
        )
        .bind(&self.tenant_id)
        .bind(index_id)
        .fetch_one(&self.pool)
        .await
        .map_err(storage_err)?;
        let probe: String = first
            .split_whitespace()
            .take(5)
            .collect::<Vec<_>>()
            .join(" ");
        let hits: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM index_chunks
              WHERE tenant_id = $1 AND index_version_id = $2
                AND ts @@ plainto_tsquery('english', $3)",
        )
        .bind(&self.tenant_id)
        .bind(index_id)
        .bind(&probe)
        .fetch_one(&self.pool)
        .await
        .map_err(storage_err)?;
        Ok(
            serde_json::json!({ "chunks": count, "self_probe_hits": hits,
            "location_coverage": self.index_location_coverage(index_id).await? }),
        )
    }

    /// Drop chunk data for inactive versions beyond the newest `keep`
    /// (manifests stay resolvable — provenance never breaks, storage does
    /// get reclaimed).
    pub async fn retire_old(&self, shape_ref: &str, keep: u32) -> Result<u64> {
        let tx = self.pool.begin().await.map_err(storage_err)?;
        self.retire_old_in(tx, shape_ref, keep).await
    }

    /// The same for a run, which has to hold its lease until the commit.
    pub async fn retire_old_under(
        &self,
        lease: &RunLease,
        shape_ref: &str,
        keep: u32,
    ) -> Result<u64> {
        let mut tx = self.pool.begin().await.map_err(storage_err)?;
        lease.hold(&mut tx).await?;
        self.retire_old_in(tx, shape_ref, keep).await
    }

    async fn retire_old_in(
        &self,
        mut tx: Transaction<'_, Postgres>,
        shape_ref: &str,
        keep: u32,
    ) -> Result<u64> {
        let retired = sqlx::query(
            r#"
            DELETE FROM index_chunks
             WHERE tenant_id = $1 AND index_version_id IN (
                SELECT id FROM index_versions
                 WHERE tenant_id = $1 AND shape_ref = $2 AND NOT active
                   AND collection_id IS NULL
                   AND id NOT IN (SELECT index_version_id FROM index_version_waits
                                   WHERE tenant_id = $1 AND ended_because IS NULL)
                 ORDER BY built_at DESC OFFSET $3
             )
            "#,
        )
        .bind(&self.tenant_id)
        .bind(shape_ref)
        .bind(keep as i64)
        .execute(&mut *tx)
        .await
        .map_err(storage_err)?;
        tx.commit().await.map_err(storage_err)?;
        Ok(retired.rows_affected())
    }

    pub async fn source_count(&self, shape_ref: &str) -> Result<i64> {
        sqlx::query_scalar("SELECT COUNT(*) FROM sources WHERE tenant_id = $1 AND shape_ref = $2")
            .bind(&self.tenant_id)
            .bind(shape_ref)
            .fetch_one(&self.pool)
            .await
            .map_err(storage_err)
    }

    /// Side-by-side index build over every source bound to `shape_ref`.
    /// `activate` = immediate cutover (the REST /build convenience); runbook
    /// pipelines build inactive and cut over at their approval-gated step.
    /// Idempotent: an existing identical version is not rebuilt.
    pub async fn build_index(
        &self,
        shape_ref: &str,
        max_chars: usize,
        watermark_seq: u64,
        activate: bool,
    ) -> Result<IndexVersion> {
        let mut timer =
            IndexBuildTimer::start(self.index_build_observer.as_deref(), IndexBuildKind::Shape);
        let after = if activate {
            AfterBuild::Activate
        } else {
            AfterBuild::Refresh
        };
        let result = self
            .build_shape_index(shape_ref, max_chars, watermark_seq, after, &mut timer)
            .await;
        timer.finish(&result);
        result
    }

    /// Build or find the version without changing what the shape serves.
    /// An identical version that is already active keeps its watermark.
    pub async fn build_index_version(
        &self,
        shape_ref: &str,
        max_chars: usize,
        watermark_seq: u64,
    ) -> Result<IndexVersion> {
        let mut timer =
            IndexBuildTimer::start(self.index_build_observer.as_deref(), IndexBuildKind::Shape);
        let result = self
            .build_shape_index(
                shape_ref,
                max_chars,
                watermark_seq,
                AfterBuild::KeepServing,
                &mut timer,
            )
            .await;
        timer.finish(&result);
        result
    }

    async fn build_shape_index(
        &self,
        shape_ref: &str,
        max_chars: usize,
        watermark_seq: u64,
        after: AfterBuild,
        timer: &mut IndexBuildTimer<'_>,
    ) -> Result<IndexVersion> {
        let max_chars = self.chunk_limit(max_chars);
        self.assert_scope_readable("shape", shape_ref).await?;
        let watermark_seq = pg_watermark(watermark_seq)?;
        let sources = sqlx::query(
            "SELECT source_id, filename, content_hash, media_type, bytes_len FROM sources
              WHERE tenant_id = $1 AND shape_ref = $2 ORDER BY source_id",
        )
        .bind(&self.tenant_id)
        .bind(shape_ref)
        .fetch_all(&self.pool)
        .await
        .map_err(storage_err)?;
        timer.intended_sources(sources.len());
        if sources.is_empty() {
            return Err(KernelError::InvalidInput(format!(
                "no sources bound to shape '{shape_ref}' — PutSource with shape_ref first"
            )));
        }

        let source_hashes: Vec<String> = sources
            .iter()
            .map(|r| r.get::<String, _>("content_hash"))
            .collect();
        // Identity pairs id WITH hash: two sources sharing bytes are distinct
        // indexes, and re-putting one path with new bytes rebuilds.
        let source_set: Vec<String> = sources
            .iter()
            .map(|r| {
                format!(
                    "{}:{}",
                    r.get::<String, _>("source_id"),
                    r.get::<String, _>("content_hash")
                )
            })
            .collect();
        let chunker = self.chunker_version();
        let extractors = self.extractor_version();
        let recipe_sources = self.index_recipe_sources(&source_set, &sources);
        let mut identity =
            format!("{shape_ref}|{chunker}|{LOCAL_EMBEDDER}|{extractors}|{recipe_sources}");

        let mut manifest = serde_json::json!({
            "shape_ref": shape_ref,
            "chunker": chunker,
            "extractors": extractors,
            "embedder": { "provider": "local", "model": LOCAL_EMBEDDER, "dims": EMBED_DIMS },
            "source_set": source_hashes,
            "max_chars": max_chars,
        });
        self.bind_reuse_recipe(&mut identity, &mut manifest, max_chars);
        let (index_id, exists) = self.resolve_recipe_version(&identity).await?;
        if self.exact_max_chars.is_some() {
            manifest["location_coverage_sources"] = serde_json::json!(sources.len());
        }

        let mut deferred = DeferredDocuments::new(self.extractors.isolated_policy());
        if exists {
            timer.reuse_sources();
        } else {
            timer.phase(IndexBuildPhase::Write);
            let mut tx = self.pool.begin().await.map_err(storage_err)?;
            munarium_store_pg::source_retention::build_checks_retention(&mut tx).await?;
            if let Some(running) = self.worker_defaults {
                munarium_store_pg::document_defaults::guard_build(&mut tx, running).await?;
            }
            // Reading and extracting a document can take long. Only a build
            // of this same version waits for the transaction. A change of the
            // worker defaults is refused meanwhile.
            munarium_store_pg::session::allow_idle(&mut tx, None)
                .await
                .map_err(storage_err)?;
            sqlx::query(
                "INSERT INTO index_versions (tenant_id, id, shape_ref, manifest, watermark_seq, active)
                 VALUES ($1, $2, $3, $4, $5, false)",
            )
            .bind(&self.tenant_id)
            .bind(&index_id)
            .bind(shape_ref)
            .bind(&manifest)
            .bind(watermark_seq)
            .execute(&mut *tx)
            .await
            .map_err(storage_err)?;

            let mut states = Vec::with_capacity(sources.len());
            for row in &sources {
                timer.begin_source();
                let sid: String = row.get("source_id");
                let path: String = row.get("filename");
                let hash: String = row.get("content_hash");
                let media_type: String = row.get("media_type");
                let key = SourceKey::new(&self.tenant_id, &path, &hash)?;
                let extracted = match self.room_for(row.get("bytes_len"), None).await {
                    Ok(_room) => {
                        let bytes = self.sources.get(&key).await?;
                        timer.source_fetched(bytes.len());
                        self.assert_build_bytes(&bytes, &hash)?;
                        self.extract_build_source(
                            &media_type,
                            &path,
                            Arc::new(bytes),
                            None,
                            Some(carried::CarriedSource {
                                scope: carried::Scope::Shape(shape_ref),
                                source_id: &sid,
                                content_hash: &hash,
                                media_type: &media_type,
                            }),
                        )
                        .await?
                    }
                    Err(refused) => munarium_extract::Located::unknown(refused),
                };
                deferred.observe(&sid, &extracted.extracted)?;
                timer.phase(IndexBuildPhase::Prepare);
                let chunks = self.prepare_index_chunks(&extracted, max_chars)?;
                timer.phase(IndexBuildPhase::Write);
                states.push(self.note_extraction(
                    row.get("source_id"),
                    row.get("content_hash"),
                    &extracted.extracted,
                ));
                self.record_chunk_provenance(&mut tx, &index_id, &sid, &path, chunks.metadata)
                    .await?;
                if let Some(outcome) = chunks.outcome {
                    self.record_source_outcome(&mut tx, &index_id, &sid, &hash, &path, &outcome)
                        .await?;
                }
                timer.phase(IndexBuildPhase::Prepare);
                for (ordinal, chunk) in chunks.texts.iter().enumerate() {
                    if ordinal > 0 {
                        timer.phase(IndexBuildPhase::Prepare);
                    }
                    let insert = sqlx::query(
                        "INSERT INTO index_chunks
                            (tenant_id, index_version_id, chunk_id, source_id, source_hash, ordinal, text, embedding)
                         VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
                    )
                    .bind(&self.tenant_id)
                    .bind(&index_id)
                    // chunk_id keys on source_id, not the hash: two sources
                    // with identical bytes would otherwise collide here.
                    .bind(format!("{sid}#{ordinal}"))
                    .bind(&sid)
                    .bind(&hash)
                    .bind(i32::try_from(ordinal).map_err(|_| {
                        KernelError::Storage("chunk ordinal exceeds PostgreSQL INTEGER".into())
                    })?)
                    .bind(chunk)
                    .bind(Vector::from(local_embed(chunk)));
                    timer.phase(IndexBuildPhase::Write);
                    insert.execute(&mut *tx).await.map_err(storage_err)?;
                }
                timer.finish_source(&extracted.extracted, chunks.texts.len());
            }
            timer.phase(IndexBuildPhase::Write);
            self.record_deferred(&mut *tx, &index_id, &deferred).await?;
            self.write_extraction_states(&mut tx, &states).await?;
            let ids: Vec<String> = sources.iter().map(|row| row.get("source_id")).collect();
            munarium_store_pg::source_retention::assert_built_sources(
                &mut tx,
                &self.tenant_id,
                &ids,
            )
            .await?;
            timer.phase(IndexBuildPhase::Commit);
            tx.commit().await.map_err(storage_err)?;
            timer.committed();
        }

        timer.phase(IndexBuildPhase::Finish);
        if !deferred.skipped().is_empty() {
            deferred.finish(&self.tenant_id, &format!("shape:{shape_ref}"));
        }
        // Refresh the watermark of an identical version. An unchanged value
        // leaves the row alone, so a pending approval stays valid.
        sqlx::query(
            "UPDATE index_versions SET watermark_seq = $3
              WHERE tenant_id = $1 AND id = $2 AND watermark_seq IS DISTINCT FROM $3
                AND ($4 OR NOT active)",
        )
        .bind(&self.tenant_id)
        .bind(&index_id)
        .bind(watermark_seq)
        .bind(after != AfterBuild::KeepServing)
        .execute(&self.pool)
        .await
        .map_err(storage_err)?;

        if after == AfterBuild::Activate {
            self.activate_index(shape_ref, &index_id).await?;
        }
        self.index_version_by_id(&index_id).await
    }

    pub async fn index_version_by_id(&self, index_id: &str) -> Result<IndexVersion> {
        let row = sqlx::query(
            "SELECT id, shape_ref, manifest, watermark_seq, active
               FROM index_versions WHERE tenant_id = $1 AND id = $2",
        )
        .bind(&self.tenant_id)
        .bind(index_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(storage_err)?
        .ok_or_else(|| KernelError::NotFound {
            kind: "index",
            id: index_id.to_string(),
        })?;
        Ok(IndexVersion {
            id: row.get("id"),
            shape_ref: row.get("shape_ref"),
            manifest: row.get("manifest"),
            event_watermark: read_watermark(row.get("watermark_seq"))?,
            active: row.get("active"),
        })
    }

    /// Which index version a LEGACY shape-scoped search uses, and its
    /// watermark. Public for the same reason as `resolve_index_version`: the
    /// datastore serving path resolves the same version the PostgreSQL path
    /// would have, and only the physical artifact is the datastore's choice.
    pub async fn resolve_index(
        &self,
        shape_ref: &str,
        index_version: Option<&str>,
    ) -> Result<(String, u64)> {
        let row = match index_version {
            Some(id) => sqlx::query(
                "SELECT id, watermark_seq FROM index_versions WHERE tenant_id = $1 AND id = $2",
            )
            .bind(&self.tenant_id)
            .bind(id)
            .fetch_optional(&mut *self.reader().await?)
            .await
            .map_err(storage_err)?,
            // Legacy shape-scoped resolution: the collection-scoped active
            // index (collection_id NOT NULL) is served by search_collection,
            // and its chunks live in collection_chunks, not index_chunks —
            // never resolve it here.
            None => sqlx::query(
                "SELECT id, watermark_seq FROM index_versions
                  WHERE tenant_id = $1 AND shape_ref = $2 AND active AND collection_id IS NULL",
            )
            .bind(&self.tenant_id)
            .bind(shape_ref)
            .fetch_optional(&mut *self.reader().await?)
            .await
            .map_err(storage_err)?,
        };
        let row = row.ok_or_else(|| KernelError::NotFound {
            kind: "index",
            id: index_version.unwrap_or(shape_ref).to_string(),
        })?;
        Ok((row.get("id"), read_watermark(row.get("watermark_seq"))?))
    }
}

impl PgRetrieval {
    /// The older search by shape, over the active index of the shape.
    pub async fn hybrid_search(&self, q: HybridQuery) -> Result<SearchResult> {
        self.assert_scope_readable("shape", &q.shape_ref).await?;
        let (index_id, watermark) = self
            .resolve_index(&q.shape_ref, q.index_version.as_deref())
            .await?;
        let candidate_n = LEGACY_CANDIDATE_N;

        // lexical candidates
        // OR-semantics lexical leg — same rewrite as the collection path
        // (see collections.rs `search_collection`): rank by matched-term
        // density rather than demanding every term.
        let lexical = sqlx::query(
            "SELECT chunk_id, source_id, source_hash, text,
                    ts_rank(ts, q.q) AS rank
               FROM index_chunks,
                    (SELECT replace(plainto_tsquery('english', $3)::text,
                                    ' & ', ' | ')::tsquery AS q) q
              WHERE tenant_id = $1 AND index_version_id = $2
                AND ts @@ q.q
              ORDER BY rank DESC LIMIT $4",
        )
        .bind(&self.tenant_id)
        .bind(&index_id)
        .bind(&q.query)
        .bind(candidate_n)
        .fetch_all(&mut *self.reader().await?)
        .await
        .map_err(storage_err)?;

        // vector candidates (cosine distance ascending)
        let qvec = Vector::from(local_embed(&q.query));
        let vector = sqlx::query(
            "SELECT chunk_id, source_id, source_hash, text, (embedding <=> $3) AS distance
               FROM index_chunks
              WHERE tenant_id = $1 AND index_version_id = $2
              ORDER BY embedding <=> $3 LIMIT $4",
        )
        .bind(&self.tenant_id)
        .bind(&index_id)
        .bind(&qvec)
        .bind(candidate_n)
        .fetch_all(&mut *self.reader().await?)
        .await
        .map_err(storage_err)?;

        // reciprocal rank fusion, k = 60 (shape-configurable upstream)
        let mut hits = rrf_fuse(&lexical, &vector, 60.0);
        hits.truncate(if q.top_k == 0 { 10 } else { q.top_k });

        let envelope = self.envelope_for(&mut hits, index_id, watermark).await?;
        self.assert_sources_readable(&envelope.source_ids).await?;
        Ok(SearchResult { hits, envelope })
    }

    /// The active index version of a shape.
    pub async fn index_version(&self, shape_ref: &str) -> Result<IndexVersion> {
        let row = sqlx::query(
            "SELECT id, shape_ref, manifest, watermark_seq, active
               FROM index_versions
              WHERE tenant_id = $1 AND shape_ref = $2 AND active AND collection_id IS NULL",
        )
        .bind(&self.tenant_id)
        .bind(shape_ref)
        .fetch_optional(&self.pool)
        .await
        .map_err(storage_err)?
        .ok_or_else(|| KernelError::NotFound {
            kind: "index",
            id: shape_ref.to_string(),
        })?;
        Ok(IndexVersion {
            id: row.get("id"),
            shape_ref: row.get("shape_ref"),
            manifest: row.get("manifest"),
            event_watermark: read_watermark(row.get("watermark_seq"))?,
            active: row.get("active"),
        })
    }
}

/// Spread bounded samples across long files instead of sampling only headers.
fn sample_text(text: &str, budget: usize) -> String {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= budget {
        return text.to_string();
    }
    if budget < 9 {
        return chars.into_iter().take(budget).collect();
    }
    let width = (budget - 6) / 3;
    [0, (chars.len() - width) / 2, chars.len() - width]
        .iter()
        .map(|&start| chars[start..start + width].iter().collect::<String>())
        .collect::<Vec<_>>()
        .join("\n…\n")
}

#[cfg(test)]
mod extraction_tests;
#[cfg(test)]
mod replica_reads;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chunker_is_deterministic_and_packs() {
        let text = "para one\n\npara two\n\npara three";
        let a = chunk_text(text, 2000);
        assert_eq!(a.len(), 1);
        let b = chunk_text(text, 10);
        assert!(b.len() >= 3);
        assert_eq!(chunk_text(text, 10), b);
    }

    #[test]
    fn embedder_is_deterministic_and_normalized() {
        let a = local_embed("the quick brown fox");
        let b = local_embed("the quick brown fox");
        assert_eq!(a, b);
        let norm: f32 = a.iter().map(|x| x * x).sum::<f32>().sqrt();
        assert!((norm - 1.0).abs() < 1e-5);
        assert_ne!(local_embed("alpha"), local_embed("omega"));
    }

    #[test]
    fn query_expansion_is_conditional_case_insensitive_and_deduplicated() {
        let rules = vec![
            QueryExpansionRule {
                when_any: vec!["visit".into(), "visited".into()],
                add_terms: vec!["journey".into(), "tour".into(), "cities".into()],
            },
            QueryExpansionRule {
                when_any: vec!["cities".into()],
                add_terms: vec!["town".into(), "place".into()],
            },
        ];
        assert_eq!(
            expand_query("What CITIES did Washington VISIT?", &rules),
            "What CITIES did Washington VISIT? journey tour town place"
        );
        assert_eq!(
            expand_query("Who commanded the army?", &rules),
            "Who commanded the army?"
        );
    }

    fn hit(
        chunk_id: &str,
        per_collection_score: f64,
        lexical_score: Option<f64>,
        vector_distance: Option<f64>,
    ) -> SearchHit {
        SearchHit {
            chunk_id: chunk_id.into(),
            source_id: format!("src-{chunk_id}"),
            source_path: format!("{chunk_id}.md"),
            source_content_hash: "0".repeat(64),
            text: String::new(),
            score: per_collection_score,
            lexical_rank: lexical_score.map(|_| 1),
            vector_rank: vector_distance.map(|_| 1),
            lexical_score,
            vector_distance,
            metadata: None,
        }
    }

    fn coll(name: &str, hits: Vec<SearchHit>) -> crate::CollectionSearchResult {
        crate::CollectionSearchResult {
            collection_id: format!("col-{name}"),
            collection_name: name.into(),
            result: munarium_core::retrieval::SearchResult {
                hits,
                envelope: munarium_core::retrieval::ProvenanceEnvelope {
                    chunk_ids: vec![],
                    source_ids: vec![],
                    source_paths: vec![],
                    source_content_hashes: vec![],
                    index_version: "idx-test".into(),
                    event_watermark: 0,
                    provider_fingerprint: None,
                },
            },
        }
    }

    /// The 2026-08-24 due-diligence starvation regression: a relevant
    /// collection's deep results (strong raw leg scores) must outrank an
    /// irrelevant collection's rank-1 (weak raw leg scores). Under the old
    /// per-collection-score merge, every collection's rank-1 tied at
    /// 1/(rrf_k+1) and top_k slots went one-per-collection.
    #[test]
    fn merge_fuses_globally_not_by_per_collection_rank() {
        let rrf_k = 60.0;
        let rank1 = 1.0 / (rrf_k + 1.0);
        let rank2 = 1.0 / (rrf_k + 2.0);
        // Relevant collection: two strong lexical matches, close vectors.
        let relevant = coll(
            "commercial",
            vec![
                hit("com-a", rank1, Some(0.9), Some(0.20)),
                hit("com-b", rank2, Some(0.7), Some(0.25)),
            ],
        );
        // Irrelevant collections: no lexical match at all — their rank-1s
        // exist only because the vector leg has no floor.
        let noise1 = coll("tax", vec![hit("tax-a", rank1, None, Some(0.90))]);
        let noise2 = coll("insurance", vec![hit("ins-a", rank1, None, Some(0.95))]);

        let merged = merge_hits(&[relevant, noise1, noise2], 3, rrf_k);
        let order: Vec<&str> = merged.iter().map(|(_, h)| h.chunk_id.as_str()).collect();
        // Both relevant docs beat every noise rank-1.
        assert_eq!(&order[..2], &["com-a", "com-b"], "got {order:?}");
        // Scores are the fused global scores, strictly ordered.
        assert!(merged.windows(2).all(|w| w[0].1.score >= w[1].1.score));
        // The old bug's signature — three identical rank-1 scores — is gone.
        assert!(merged[0].1.score > merged[2].1.score);
    }

    /// Hits with no raw leg evidence (legacy producer) sort last but are
    /// still returned deterministically.
    #[test]
    fn merge_puts_scoreless_hits_last() {
        let a = coll("with-evidence", vec![hit("ev-a", 0.016, Some(0.5), None)]);
        let b = coll("legacy", vec![hit("old-a", 0.016, None, None)]);
        let merged = merge_hits(&[a, b], 10, 60.0);
        assert_eq!(merged.len(), 2);
        assert_eq!(merged[0].1.chunk_id, "ev-a");
        assert_eq!(merged[1].1.chunk_id, "old-a");
        assert_eq!(merged[1].1.score, 0.0);
    }
}

/// The built-in bag-of-words embedder, behind the backend-neutral trait.
///
/// Wraps the same `local_embed` and blend the search path has always used, so
/// moving preparation up to the coordinator changes where the vector is
/// computed and not what it is. `weighted_query_embedding`'s early-exit cases
/// are preserved exactly: identical texts or weight >= 1 embed the expanded
/// query alone, weight <= 0 embeds the original alone, and only the middle
/// blends -- which matters, because embedding twice and blending is NOT
/// bit-identical to embedding once.
#[derive(Debug, Clone, Copy, Default)]
pub struct LocalHashEmbedder;

impl munarium_core::retrieval::QueryEmbedder for LocalHashEmbedder {
    fn embed(&self, text: &str) -> Vec<f32> {
        local_embed(text)
    }

    fn blend(&self, original: &str, expanded: &str, weight: f32) -> Vec<f32> {
        collections::weighted_query_embedding(original, expanded, weight)
    }

    fn fingerprint(&self) -> String {
        format!("local/{LOCAL_EMBEDDER}/{EMBED_DIMS}")
    }

    fn dimensions(&self) -> usize {
        EMBED_DIMS
    }
}

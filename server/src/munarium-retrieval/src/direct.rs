// SPDX-License-Identifier: Apache-2.0
//! The direct build: one extraction pass, two indexes, and the
//! `idx2-` identity that records what actually happened.
//!
//! The mirror re-reads chunks PostgreSQL committed; the direct build extracts
//! ONCE and fans the same prepared chunks to both sinks — the PostgreSQL
//! chunk tables (through a short, insert-only transaction) and the datastore
//! artifact (through the same attempt-leased publication path the mirror
//! uses). No provider or extraction work is duplicated, and no transaction
//! spans extraction (§7.2).
//!
//! ## The identity
//!
//! A direct build's version id is `idx2-` + sha256(canonical `BuildSpec`),
//! and the spec is a RECORD, not a reconstruction: real per-source extraction
//! outcomes, real snapshot, `reconstructed: false`. That is why extraction
//! runs before the id exists — the id is a hash of what extraction produced.
//! Engine and physical knobs stay out of it, so an engine upgrade re-binds
//! artifacts without touching the version a session pinned.
//!
//! ## What this does NOT do
//!
//! Activation. A built version is inert until an operator (or the caller,
//! explicitly) activates it — and activation for datastore-served scopes goes
//! through the guarded coordinator path, which refuses to activate a version
//! whose `serving` binding does not exist (§7.3 logical activation step 3).

use std::sync::Arc;

use munarium_core::retrieval::IndexVersion;
use munarium_core::{KernelError, Result};
use munarium_datastore::model::{
    ArtifactBuildPlan, BuildSpec, Chunker, Embedder, ExtractionOutcome, ExtractionStatus,
    Extractor, IndexOptions, LexicalAnalysis, Metric, Normalization, Param, ShapeRef, Snapshot,
    SourceRef, StopTerms,
};
use munarium_datastore::PreparedChunk;
use munarium_retrieval_pg::direct::{BuiltChunk, PreparedBuild, PreparedSummary, SpooledBuild};
use munarium_retrieval_pg::{
    PgRetrieval, CHUNKER_VERSION, EXACT_CHUNKER_VERSION, REUSE_RECIPE_VERSION,
};
use munarium_store_pg::jobs::{JobFence, ProgressPhase};

use crate::build_metrics::{IndexBuildKind, IndexBuildPhase, IndexBuildTimer};
use crate::inference::{LearnedBuild, LearnedVectors};
use crate::mirror::{
    direct_index_with_feed, direct_plan, name_space, ChunkFeed, InOrder, MirrorContext,
    MirrorOutcome, MirrorTarget, PreparedPassages,
};
use crate::parts::{divide, existing_plan, sealed_part, Division};

use munarium_retrieval_pg::direct::DirectSpoolLimits as PgSpoolLimits;
pub use munarium_retrieval_pg::direct::{free_bytes, reclaim_direct_spools, DirectBuildGuard};

/// Execution limits for the queued direct build's two sinks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DirectSpoolLimits {
    pg: PgSpoolLimits,
    seal_bytes: Option<u64>,
}

impl DirectSpoolLimits {
    pub fn new(
        parallel_sources: usize,
        preparation_bytes: usize,
        spool_bytes: u64,
    ) -> Result<Self> {
        Ok(Self {
            pg: PgSpoolLimits::new(parallel_sources, preparation_bytes, spool_bytes)?,
            seal_bytes: None,
        })
    }

    /// Parallel sources, total preparation bytes and temporary disk quota.
    pub fn bounds(self) -> (usize, usize, u64) {
        self.pg.bounds()
    }

    /// Let each attempt take a share of the disk that is free at its start.
    pub fn sharing_disk(mut self) -> Self {
        self.pg = self.pg.sharing_disk();
        self
    }

    /// Spool bytes of an attempt that started now and follows the disk.
    pub fn disk_share(self, staging_root: &std::path::Path) -> Option<u64> {
        self.pg
            .with_seal_budget(self.seal_bytes.unwrap_or(0))
            .disk_share(staging_root)
    }

    /// Opt into streaming Datastore seal with a positive staging byte cap.
    pub fn with_seal_bytes(mut self, bytes: u64) -> Result<Self> {
        if bytes == 0 {
            return Err(KernelError::InvalidInput(
                "MUNARIUM_DATASTORE_DIRECT_SEAL_BYTES must be positive".into(),
            ));
        }
        self.seal_bytes = Some(bytes);
        Ok(self)
    }

    /// Whether the seal has a byte budget and makes one artifact of any size.
    pub fn seals_one_artifact(self) -> bool {
        self.seal_bytes.is_some()
    }
}

enum Preparation<'a> {
    Memory(PreparedBuild),
    Spool(SpooledBuild, &'a JobFence),
}

impl crate::Retrieval {
    /// Bind preparation and its blocking workers to the builder's reservation.
    pub fn with_direct_guard(mut self, guard: std::sync::Arc<dyn DirectBuildGuard>) -> Self {
        self.pg = self.pg.with_direct_guard(guard);
        self
    }

    /// The queued direct build with optional PostgreSQL preparation bounds.
    pub async fn build_collection_direct_with_limits(
        &self,
        ctx: &MirrorContext,
        collection_id: &str,
        max_chars: usize,
        watermark_seq: u64,
        limits: Option<DirectSpoolLimits>,
    ) -> Result<DirectBuildOutcome> {
        build_direct(
            ctx,
            &self.pg,
            collection_id,
            max_chars,
            watermark_seq,
            limits,
        )
        .await
    }

    /// Whether a semantic index of the collection keeps its passages only in
    /// parts: the setting allows it, and the active version is that large.
    pub async fn semantic_index_in_parts(&self, collection_id: &str) -> Result<bool> {
        let Some(from) = self.pg.passages_in_parts() else {
            return Ok(false);
        };
        let active = self
            .pg
            .current_active_collection_index(collection_id)
            .await?;
        Ok(match active {
            Some(active) => self.pg.version_facts(&active).await?.chunks >= from,
            None => false,
        })
    }

    /// A queued build of a semantic index with its passages and vectors only
    /// in parts. It is never activated here.
    #[allow(clippy::too_many_arguments)]
    pub async fn build_semantic_in_parts(
        &self,
        ctx: &MirrorContext,
        collection_id: &str,
        max_chars: usize,
        watermark_seq: u64,
        limits: DirectSpoolLimits,
        learned: &LearnedBuild<'_>,
        timer: &mut IndexBuildTimer<'_>,
    ) -> Result<DirectBuildOutcome> {
        // Only the spool of a queued build feeds the parts with learned vectors.
        if ctx.job_fence.is_none() || limits.seals_one_artifact() {
            return Err(KernelError::InvalidInput(
                "a semantic index in parts needs a queued build without \
                 MUNARIUM_DATASTORE_DIRECT_SEAL_BYTES"
                    .into(),
            ));
        }
        // The caller has decided where the passages go.
        let pg = self.pg.clone().with_passages_in_parts_from(Some(0));
        build_direct_inner(
            ctx,
            &pg,
            collection_id,
            max_chars,
            watermark_seq,
            Some(limits),
            Some(learned),
            timer,
        )
        .await
    }
}

/// What a direct build produced, all identities included.
#[derive(Debug)]
pub struct DirectBuildOutcome {
    /// The `idx2-` logical version — the spec's own hash.
    pub index_version_id: String,
    /// Whether THIS call committed the PostgreSQL rows (false = the identity
    /// already existed, which is convergence, not failure).
    pub committed: bool,
    /// What the artifact publication did.
    pub artifact: MirrorOutcome,
    /// The version that was active when the build STARTED — the
    /// `expected_active_version` a §7.3 CAS activation should pass, so a
    /// concurrent activation surfaces as superseded rather than clobbered.
    pub expected_active: Option<String>,
    pub version: IndexVersion,
}

/// Build a collection directly: extract once, commit the PostgreSQL rows in a
/// short transaction, and publish the datastore artifact from the same
/// chunks.
pub async fn build_collection_direct(
    ctx: &MirrorContext,
    pg: &PgRetrieval,
    collection_id: &str,
    max_chars: usize,
    watermark_seq: u64,
) -> Result<DirectBuildOutcome> {
    build_direct(ctx, pg, collection_id, max_chars, watermark_seq, None).await
}

async fn build_direct(
    ctx: &MirrorContext,
    pg: &PgRetrieval,
    collection_id: &str,
    max_chars: usize,
    watermark_seq: u64,
    limits: Option<DirectSpoolLimits>,
) -> Result<DirectBuildOutcome> {
    let kind = if limits.is_some() && ctx.job_fence.is_some() {
        IndexBuildKind::DirectSpool
    } else {
        IndexBuildKind::Direct
    };
    let mut timer = pg.index_build_timer(kind);
    let result = build_direct_inner(
        ctx,
        pg,
        collection_id,
        max_chars,
        watermark_seq,
        limits,
        None,
        &mut timer,
    )
    .await;
    timer.finish(&result);
    if matches!(&result, Ok(outcome) if matches!(outcome.artifact, MirrorOutcome::AlreadyRunning { .. }))
    {
        timer.deferred();
    }
    result
}

#[allow(clippy::too_many_arguments)]
async fn build_direct_inner(
    ctx: &MirrorContext,
    pg: &PgRetrieval,
    collection_id: &str,
    max_chars: usize,
    watermark_seq: u64,
    limits: Option<DirectSpoolLimits>,
    learned: Option<&LearnedBuild<'_>>,
    timer: &mut IndexBuildTimer<'_>,
) -> Result<DirectBuildOutcome> {
    // §7.2 step 1: record what is active BEFORE the work, so activation can
    // be a compare-and-swap against it.
    let expected_active = pg.current_active_collection_index(collection_id).await?;

    // The slow half — no transaction anywhere near it. A queued build checks
    // its claim before each source (ClearView R6), so a cancel stops it
    // between sources instead of after the last one.
    //
    // Inside one source, the job's stop signal cancels the extraction itself
    // (ClearView R6 with R3): an isolated PDF child is killed and reaped at
    // once, and the build stops below. A synchronous build has no signal and
    // nothing cancels it.
    ctx.checkpoint(ProgressPhase::Extracting, Some(0), None)
        .await?;
    let stop = munarium_retrieval_pg::Cancellation::new();
    if let Some(signal) = &ctx.job_signal {
        let stop = stop.clone();
        signal.on_stop(move |_| stop.cancel());
    }
    let checkpoint = |done, total| {
        ctx.checkpoint(
            ProgressPhase::Extracting,
            Some(done as u64),
            Some(total as u64),
        )
    };
    let preparation = match (limits, &ctx.job_fence) {
        (Some(limits), Some(fence)) => Preparation::Spool(
            pg.extract_collection_spooled_measured(
                collection_id,
                max_chars,
                ctx.staging_root.clone(),
                limits.pg.with_seal_budget(limits.seal_bytes.unwrap_or(0)),
                fence,
                &stop,
                checkpoint,
                timer,
            )
            .await?,
            fence,
        ),
        _ => {
            let prepared = pg
                .extract_prepared(collection_id, max_chars, checkpoint, Some(&stop), timer)
                .await;
            ctx.stop_if_signalled()?;
            Preparation::Memory(prepared?)
        }
    };
    // A stop during the last source: its extraction was cancelled, and
    // nothing of it may be committed.
    ctx.stop_if_signalled()?;
    let build = match &preparation {
        Preparation::Memory(build) => build.summary(),
        Preparation::Spool(build, _) => build.summary(),
    };

    timer.phase(IndexBuildPhase::Plan);
    // The REAL spec, from what extraction actually did.
    let mut spec = direct_spec(collection_id, watermark_seq, &build, pg)?;
    if let Some(learned) = learned {
        // Without a passage there is no embedding space to name.
        let embedder = spec.embedder.as_mut().ok_or_else(|| {
            KernelError::InvalidInput("a semantic index needs a document that is not denied".into())
        })?;
        embedder.model = learned.stage.space.identity.clone();
        embedder.dimensions = learned.stage.space.dimensions as u32;
    }
    let index_version_id = spec
        .index_version_id()
        .map_err(|e| KernelError::InvalidInput(format!("canonical spec: {e}")))?;

    let mut manifest = serde_json::json!({
        "collection_id": collection_id,
        "collection_name": build.info.name,
        "shape_ref": build.info.shape_ref,
        "chunker": CHUNKER_VERSION,
        "extractors": pg.extractor_version(),
        "embedder": {
            "provider": "local",
            "model": munarium_retrieval_pg::LOCAL_EMBEDDER,
            "dims": munarium_retrieval_pg::EMBED_DIMS,
        },
        "source_set": build.sources.iter().map(|s| s.content_hash.clone()).collect::<Vec<_>>(),
        "max_chars": max_chars,
        // What distinguishes this row from an `idx-` build at a glance, and
        // the statement that its id is a spec hash rather than a recipe hash.
        "direct": true,
        "spec_version": spec.spec_version,
    });
    if let Some(learned) = learned {
        manifest["semantic"] = learned.stage.space.manifest();
    }
    if pg.extraction_reuse_enabled() {
        manifest["recipe"] = serde_json::json!(REUSE_RECIPE_VERSION);
        manifest["chunker"] = serde_json::json!(spec.chunker.version);
        manifest["max_chars"] = serde_json::json!(build.max_chars);
        manifest["extraction_profile_sha256"] =
            serde_json::json!(spec.extractor.config["profile_sha256"]);
    }

    // The short half. A queued build commits under its job claim's lock, with
    // the version's job and generation attribution, or not at all
    // (ClearView R4); a synchronous build (`job_fence: None`) is unchanged.
    let committed = match &preparation {
        Preparation::Spool(build, fence) => {
            pg.commit_spooled_index_measured(
                collection_id,
                &index_version_id,
                &manifest,
                watermark_seq,
                build,
                fence,
                timer,
            )
            .await?
        }
        Preparation::Memory(build) => {
            pg.commit_prepared_index_measured(
                collection_id,
                &index_version_id,
                &manifest,
                watermark_seq,
                build,
                ctx.job_fence.as_ref(),
                timer,
            )
            .await?
        }
    };

    // ClearView R6: the boundary between the PostgreSQL commit and the
    // artifact attempt. A build stopped here has a committed logical version
    // attributed to its job and generation, and no attempt; the outcome read
    // reports exactly that.
    timer.phase(IndexBuildPhase::Stage);
    ctx.inject(crate::mirror::BuildPhase::AfterLogicalCommit)?;
    if learned.is_some() {
        timer.phase(IndexBuildPhase::Embed);
    }
    let sources = build.sources.len() as u64;
    ctx.checkpoint(ProgressPhase::Sealing, Some(sources), Some(sources))
        .await?;

    // The plan records the actual chunk count from this preparation, even
    // when the logical commit converged on an existing PostgreSQL version.
    let target = MirrorTarget::Collection { collection_id };
    if learned.is_some() && !pg.in_parts(&index_version_id).await? {
        return Err(KernelError::Storage(format!(
            "the semantic index {index_version_id} has no passages in parts"
        )));
    }
    let artifact = match (preparation, limits.and_then(|limits| limits.seal_bytes)) {
        (_, _) if sources == 0 => {
            direct_index_with_feed(
                ctx,
                pg,
                target,
                &index_version_id,
                &spec,
                &direct_plan(false, 0, &ctx.vector_policy),
                ChunkFeed::Prepared(Vec::new()),
                Some(timer),
                None,
            )
            .await?
        }
        (Preparation::Memory(build), _) => {
            let count = build.chunks.len() as u64;
            let feed = if pg.in_parts(&index_version_id).await? {
                in_order(PreparedPassages::Memory(build.chunks.into_iter()), None)
            } else if in_several_parts(ctx, count) {
                ChunkFeed::Export(target)
            } else {
                ChunkFeed::Prepared(build.chunks.into_iter().map(artifact_chunk).collect())
            };
            seal_collection(
                ctx,
                pg,
                target,
                &index_version_id,
                &spec,
                count,
                feed,
                timer,
            )
            .await?
        }
        // Also with a seal budget, if a build without one committed the version.
        (Preparation::Spool(build, fence), _) if pg.in_parts(&index_version_id).await? => {
            let spans = pg.document_spans(collection_id, &index_version_id).await?;
            let count = spans.iter().map(|d| d.passages as u64).sum();
            let reader = pg.read_spooled_chunks(&build, collection_id, fence).await?;
            let vectors = learned.map(|build| {
                Arc::new(LearnedVectors {
                    pg,
                    tenant: ctx.catalog.tenant_id(),
                    collection: collection_id,
                    version: &index_version_id,
                    build,
                    fence: Some(fence),
                    signal: ctx.job_signal.as_ref(),
                })
            });
            let feed = in_order(PreparedPassages::Spool(reader), vectors);
            seal_collection(
                ctx,
                pg,
                target,
                &index_version_id,
                &spec,
                count,
                feed,
                timer,
            )
            .await?
        }
        (Preparation::Spool(build, fence), None) => {
            let mut reader = pg.read_spooled_chunks(&build, collection_id, fence).await?;
            let (mut chunks, mut count) = (Vec::new(), 0);
            while let Some(chunk) = reader.next_chunk().await? {
                count += 1;
                // The parts are read one after another from PostgreSQL.
                match in_several_parts(ctx, count) {
                    true => chunks = Vec::new(),
                    false => chunks.push(artifact_chunk(chunk)),
                }
            }
            drop(reader);
            let feed = match in_several_parts(ctx, count) {
                true => ChunkFeed::Export(target),
                false => ChunkFeed::Prepared(chunks),
            };
            seal_collection(
                ctx,
                pg,
                target,
                &index_version_id,
                &spec,
                count,
                feed,
                timer,
            )
            .await?
        }
        (Preparation::Spool(build, fence), Some(byte_limit)) => {
            let mut reader = pg.read_spooled_chunks(&build, collection_id, fence).await?;
            let mut count = 0;
            while reader.next_chunk().await?.is_some() {
                count += 1;
            }
            drop(reader);
            let plan = direct_plan(true, count, &ctx.vector_policy);
            let reader = pg.read_spooled_chunks(&build, collection_id, fence).await?;
            direct_index_with_feed(
                ctx,
                pg,
                target,
                &index_version_id,
                &spec,
                &plan,
                ChunkFeed::Spooled {
                    reader,
                    count,
                    byte_limit,
                },
                Some(timer),
                None,
            )
            .await?
        }
    };

    timer.phase(IndexBuildPhase::Finish);
    let version = pg.index_version_by_id(&index_version_id).await?;
    Ok(DirectBuildOutcome {
        index_version_id,
        committed,
        artifact,
        expected_active,
        version,
    })
}

/// Whether an index of this size has more than one part in any case.
fn in_several_parts(ctx: &MirrorContext, passages: u64) -> bool {
    ctx.part_passages.is_some_and(|size| passages > size)
}

fn in_order<'a>(
    passages: PreparedPassages<'a>,
    learned: Option<Arc<LearnedVectors<'a>>>,
) -> ChunkFeed<'a> {
    ChunkFeed::InOrder(InOrder {
        passages: Arc::new(tokio::sync::Mutex::new(passages)),
        learned,
    })
}

/// Seal a collection version in one artifact, or in the parts that it needs.
/// `feed` gives the passages of the last artifact, or of all. The other parts
/// come from PostgreSQL, unless the version has no rows there.
#[allow(clippy::too_many_arguments)]
async fn seal_collection<'a>(
    ctx: &MirrorContext,
    pg: &PgRetrieval,
    target: MirrorTarget<'a>,
    version: &str,
    spec: &BuildSpec,
    passages: u64,
    feed: ChunkFeed<'a>,
    timer: &mut IndexBuildTimer<'_>,
) -> Result<MirrorOutcome> {
    let learned = match &feed {
        ChunkFeed::InOrder(InOrder { learned, .. }) => learned.clone(),
        _ => None,
    };
    let base = learned.as_ref().and_then(|learned| learned.build.base);
    let existing = existing_plan(ctx, version).await?;
    let mut division = match existing {
        Some(_) => None,
        None => divide(ctx, pg, &spec.scope.id, version, spec, passages, base).await?,
    };
    // The threshold counts the version's passages, also where a part holds
    // only some of them: an exact search reads every part.
    let plan_for = |passages: u64| {
        let mut plan = direct_plan(true, passages, &ctx.vector_policy);
        if let Some(learned) = &learned {
            name_space(&mut plan, &learned.build.stage.space.identity);
        }
        plan
    };
    let plan_of = |division: &Division| -> Result<ArtifactBuildPlan> {
        let mut plan = plan_for(division.passages);
        division.record(&mut plan)?;
        Ok(plan)
    };
    // A published part holds its vectors itself.
    let drop_kept = async || match &learned {
        Some(_) => pg.drop_kept_vectors(&spec.scope.id, version).await,
        None => Ok(()),
    };
    if let Some(whole) = &mut division {
        while let Some(part) = whole.next_part() {
            let plan = plan_of(&part)?;
            let from = match &feed {
                ChunkFeed::InOrder(passages) => ChunkFeed::InOrder(passages.clone()),
                _ => ChunkFeed::Export(target),
            };
            let built = direct_index_with_feed(
                ctx,
                pg,
                target,
                version,
                spec,
                &plan,
                from,
                None,
                Some(&part),
            );
            let built = built.await?;
            let published = matches!(built, MirrorOutcome::Published { .. });
            match sealed_part(built) {
                Ok(artifact_id) => whole.add_part(&part, version, &artifact_id),
                Err(elsewhere) => return Ok(elsewhere),
            }
            // An earlier run finished the other parts. What is kept now belongs
            // to a later part.
            if published {
                drop_kept().await?;
            }
        }
    }
    let plan = match (existing, &division) {
        (Some(plan), _) => plan,
        (None, Some(division)) => plan_of(division)?,
        (None, None) => plan_for(passages),
    };
    let (timer, division) = (Some(timer), division.as_ref());
    let built =
        direct_index_with_feed(ctx, pg, target, version, spec, &plan, feed, timer, division)
            .await?;
    if !matches!(built, MirrorOutcome::AlreadyRunning { .. }) {
        drop_kept().await?;
    }
    Ok(built)
}

pub(crate) fn artifact_chunk(c: BuiltChunk) -> PreparedChunk {
    use sha2::Digest as _;
    PreparedChunk {
        chunk_id: c.chunk_id,
        source_id: c.source_id,
        source_path: c.source_path,
        node_id: None,
        ordinal: c.ordinal,
        text_sha256: sha2::Sha256::digest(c.text.as_bytes()).into(),
        text: c.text,
        embedding: Some(c.embedding),
        metadata: std::collections::BTreeMap::from([
            ("source_content_hash".into(), c.source_content_hash),
            ("provenance".into(), c.metadata.to_string()),
        ]),
    }
}

/// The direct build's spec: a record of the inputs, never a reconstruction.
fn direct_spec(
    collection_id: &str,
    watermark_seq: u64,
    build: &PreparedSummary<'_>,
    pg: &PgRetrieval,
) -> Result<munarium_datastore::model::BuildSpec> {
    use sha2::Digest as _;

    let mut chunker = Chunker {
        name: "para".into(),
        version: CHUNKER_VERSION.into(),
        params: Default::default(),
    };
    let mut extractor_config = std::collections::BTreeMap::new();
    if pg.extraction_reuse_enabled() {
        let max_chars = i64::try_from(build.max_chars).map_err(|_| {
            KernelError::InvalidInput("max_chars exceeds the build spec integer range".into())
        })?;
        chunker.version = pg.chunker_version().into();
        if chunker.version == EXACT_CHUNKER_VERSION {
            chunker.name = "exact".into();
        }
        chunker
            .params
            .insert("recipe".into(), Param::Text(REUSE_RECIPE_VERSION.into()));
        chunker
            .params
            .insert("max_chars".into(), Param::Int(max_chars));
        extractor_config.insert(
            "profile_sha256".into(),
            Param::Text(pg.extraction_profile_sha256()),
        );
    }
    if !build.exclusions.is_empty() {
        extractor_config.insert(
            munarium_datastore::model::RETENTION_EXCLUSIONS_SHA256.into(),
            Param::Text(hex::encode(sha2::Sha256::digest(
                serde_json::to_vec(build.exclusions)
                    .map_err(|error| KernelError::Storage(error.to_string()))?,
            ))),
        );
    }
    // Chunks do not depend on a date, but the version's filter facts do. Keep
    // the spec of a build without dates as it was.
    let dates: Vec<_> = build
        .sources
        .iter()
        .filter_map(|s| Some((&s.source_id, s.document_date.as_ref()?)))
        .collect();
    if !dates.is_empty() {
        extractor_config.insert(
            "document_dates_sha256".into(),
            Param::Text(hex::encode(sha2::Sha256::digest(
                serde_json::to_vec(&dates)
                    .map_err(|error| KernelError::Storage(error.to_string()))?,
            ))),
        );
    }
    Ok(munarium_datastore::model::BuildSpec {
        spec_version: 1,
        scope: munarium_datastore::model::Scope {
            kind: munarium_datastore::model::ScopeKind::Collection,
            id: collection_id.to_string(),
        },
        sources: build
            .sources
            .iter()
            .map(|s| SourceRef {
                source_id: s.source_id.clone(),
                logical_path: s.filename.clone(),
                media_type: s.media_type.clone(),
                content_sha256: s.content_hash.clone(),
                revision: None,
            })
            .collect(),
        snapshot: Snapshot { watermark_seq },
        shape: ShapeRef {
            shape_ref: build.info.shape_ref.clone(),
            version: 1,
        },
        chunker,
        extractor: Extractor {
            name: "munarium-extract".into(),
            version: pg.extractor_version(),
            config: extractor_config,
            per_source: build
                .outcomes
                .iter()
                .map(|o| ExtractionOutcome {
                    source_id: o.source_id.clone(),
                    outcome: match o.status {
                        "extracted" => ExtractionStatus::Extracted,
                        "empty" => ExtractionStatus::Empty,
                        _ => ExtractionStatus::Failed,
                    },
                    extracted_text_sha256: o.extracted_text_sha256.clone(),
                    method: o.method.clone(),
                })
                .collect(),
        },
        embedder: (!build.sources.is_empty()).then(|| Embedder {
            model: munarium_retrieval_pg::LOCAL_EMBEDDER.into(),
            dimensions: munarium_retrieval_pg::EMBED_DIMS as u32,
            normalization: Normalization::L2,
            metric: Metric::Cosine,
        }),
        lexical_analysis: LexicalAnalysis {
            contract_version: munarium_datastore::lexical::ANALYZER_CONTRACT_VERSION,
            tokenizer: munarium_datastore::lexical::TOKENIZER_ID.into(),
            stemmer: "snowball-english".into(),
            stop_terms_ref: StopTerms {
                list_ref: "pg16/english".into(),
                sha256: munarium_datastore::lexical::stop_terms_sha256(),
            },
            index_options: IndexOptions {
                positions: true,
                case_folding: Some("lowercase".into()),
                accent_folding: Some("none".into()),
            },
        },
        reconstructed: false,
    })
}

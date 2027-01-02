// SPDX-License-Identifier: Apache-2.0
//! IX-2 characterization of the direct builder's current `idx2-` spec.

use std::sync::Arc;
use std::time::Duration;

use munarium_core::docintel::{AnalyzedDocument, DocumentIntelligence};
use munarium_core::KernelError;
use munarium_datastore::model::{BuildSpec, ExtractionStatus, Param};
use munarium_datastore::shard::BUILD_SPEC;
use munarium_extract::{
    Budget, DeferredPolicy, Extracted, ExtractionMethod, ExtractorRegistry, FailureClass,
    IsolatedPdfExtractor, IsolatedPdfLimits, IsolatedPdfPolicy, TextExtractor,
};
use munarium_retrieval::build_metrics::{
    IndexBuildKind, IndexBuildMetrics, IndexBuildObserver, IndexBuildOutcome, IndexBuildPhase,
    SourceOutcomes,
};
use munarium_retrieval::direct::{build_collection_direct, DirectBuildOutcome};
use munarium_retrieval::mirror::{LocalStoreFactory, MirrorContext, MirrorOutcome, VectorPolicy};
use munarium_retrieval_pg::{PgRetrieval, CHUNKER_VERSION};
use munarium_store_pg::artifacts::{ArtifactCatalog, ArtifactState};
use munarium_store_pg::attempts::BuildAttempts;
use munarium_store_pg::PgStore;

// Exercise the effective values passed by Server, with the collection and snapshot fixed.
const DIRECT_MAX_CHARS: usize = 400;
const RUNBOOK_MAX_CHARS: usize = 2000;
const WATERMARK: u64 = 7;
const PATH: &str = "identity/notes";

struct Fixture {
    pg: PgRetrieval,
    context: MirrorContext,
    collection: String,
    _artifacts: tempfile::TempDir,
    _staging: tempfile::TempDir,
}

impl Fixture {
    async fn new(bytes: &[u8]) -> Option<Self> {
        let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
            eprintln!("SKIPPED: MUNARIUM_TEST_DATABASE_URL is unset");
            return None;
        };
        let tenant = format!("ix2-direct-{}", uuid::Uuid::new_v4().simple());
        let store = PgStore::connect(&url, &tenant).await.unwrap();
        let pg = PgRetrieval::new(store.pool().clone(), &tenant);
        let collection = pg
            .ensure_collection("direct-characterization", "para", 0, &[], None)
            .await
            .unwrap()
            .id;
        let artifacts = tempfile::tempdir().unwrap();
        let staging = tempfile::tempdir().unwrap();
        let context = MirrorContext {
            part_passages: None,
            catalog: ArtifactCatalog::new(store.pool().clone(), &tenant),
            attempts: BuildAttempts::new(store.pool().clone(), &tenant),
            stores: Arc::new(LocalStoreFactory::new(artifacts.path())),
            node_id: "ix2-test".into(),
            staging_root: staging.path().to_path_buf(),
            artifact_prefix: "v1".into(),
            tenant_path_hash: "t0000".into(),
            faults: None,
            observer: None,
            vector_policy: VectorPolicy {
                approx_threshold: None,
                ..Default::default()
            },
            job_fence: None,
            job_signal: None,
            publication_damage: None,
        };
        let fixture = Self {
            pg,
            context,
            collection,
            _artifacts: artifacts,
            _staging: staging,
        };
        fixture.put(PATH, "text/plain", bytes).await;
        Some(fixture)
    }

    async fn put(&self, path: &str, media_type: &str, bytes: &[u8]) {
        let (id, _, existed) = self
            .pg
            .put_source("", media_type, path, Some("para"), bytes)
            .await
            .unwrap();
        if !existed {
            self.pg
                .bind_source(&self.collection, &id, None)
                .await
                .unwrap();
        }
    }

    async fn build(&self, max_chars: usize) -> DirectBuildOutcome {
        build_collection_direct(
            &self.context,
            &self.pg,
            &self.collection,
            max_chars,
            WATERMARK,
        )
        .await
        .unwrap()
    }

    async fn published_spec(&self, build: &DirectBuildOutcome) -> BuildSpec {
        let MirrorOutcome::Published { artifact_id, .. } = &build.artifact else {
            panic!(
                "expected publication for a cold build, got {:?}",
                build.artifact
            );
        };
        let row = self
            .context
            .catalog
            .artifact(&build.index_version_id, artifact_id)
            .await
            .unwrap()
            .unwrap();
        let store = self
            .context
            .stores
            .store_for_prefix(&row.artifact_uri)
            .unwrap();
        let spec: BuildSpec =
            serde_json::from_slice(&store.get_component(BUILD_SPEC, None).unwrap()).unwrap();
        assert_eq!(spec.index_version_id().unwrap(), build.index_version_id);
        spec
    }

    async fn texts(&self, id: &str) -> Vec<String> {
        let mut texts = Vec::new();
        self.pg
            .export_collection_chunks(&self.collection, id, |chunk| {
                texts.push(chunk.text);
                Ok(())
            })
            .await
            .unwrap();
        texts
    }
}

#[derive(Default)]
struct BuildReports(std::sync::Mutex<Vec<IndexBuildMetrics>>);

impl IndexBuildObserver for BuildReports {
    fn index_build_finished(&self, report: &IndexBuildMetrics) {
        self.0.lock().unwrap().push(report.clone());
    }
}

impl BuildReports {
    fn take(&self, kind: IndexBuildKind, outcome: IndexBuildOutcome) -> IndexBuildMetrics {
        let mut reports = self.0.lock().unwrap();
        assert_eq!(reports.len(), 1);
        let report = reports.pop().unwrap();
        assert_eq!((report.kind, report.outcome), (kind, outcome));
        assert_eq!(
            report
                .phase_durations()
                .map(|(_, duration)| duration)
                .sum::<Duration>(),
            report.total,
        );
        report
    }
}

fn assert_phases(report: &IndexBuildMetrics, phases: &[IndexBuildPhase]) {
    for phase in phases {
        assert!(
            report.phases[*phase as usize] > Duration::ZERO,
            "{phase:?}: {report:?}"
        );
    }
}

#[tokio::test]
async fn direct_metrics_reconcile_cold_cache_hit_and_converged_builds() {
    use IndexBuildOutcome::{AlreadyBuilt, Completed};
    use IndexBuildPhase::{Cache, Commit, Extract, Fetch, Prepare, Publish, Seal, Stage, Verify};

    let bytes = b"Fictional harbor notes.";
    let Some(mut fixture) = Fixture::new(bytes).await else {
        return;
    };
    let reports = Arc::new(BuildReports::default());
    fixture.pg = fixture
        .pg
        .with_extraction_reuse(true)
        .with_index_build_observer(reports.clone());

    for (max_chars, outcome, expected_sources, expected_bytes) in [
        (
            400,
            Completed,
            SourceOutcomes {
                intended: 1,
                indexed: 1,
                ..Default::default()
            },
            bytes.len() as u64,
        ),
        (
            200,
            Completed,
            SourceOutcomes {
                intended: 1,
                cache_hit: 1,
                ..Default::default()
            },
            0,
        ),
        (
            200,
            AlreadyBuilt,
            SourceOutcomes {
                intended: 1,
                reused: 1,
                ..Default::default()
            },
            0,
        ),
    ] {
        assert_eq!(
            fixture.build(max_chars).await.committed,
            outcome == Completed
        );
        let report = reports.take(IndexBuildKind::Direct, outcome);
        assert_eq!(report.sources, expected_sources);
        assert_eq!(report.source_bytes, expected_bytes);
        assert_eq!(report.committed_chunks, u64::from(outcome == Completed));
        assert_phases(&report, &[Cache, Prepare, Stage]);
        if expected_bytes > 0 {
            assert_phases(&report, &[Fetch, Verify, Extract]);
        } else {
            for phase in [Verify, Extract] {
                assert_eq!(report.phases[phase as usize], Duration::ZERO);
            }
        }
        if outcome == Completed {
            assert_phases(&report, &[Commit, Seal, Publish]);
        }
    }
}

#[tokio::test]
async fn direct_metrics_report_an_already_running_artifact_as_deferred() {
    use munarium_retrieval::mirror::BuildPhase;
    let bytes = b"Fictional harbor notes.";
    let Some(mut fixture) = Fixture::new(bytes).await else {
        return;
    };
    let owner = fixture.context.node_id.clone();
    fixture.context.faults = Some(Arc::new(|phase| {
        if matches!(phase, BuildPhase::AfterCatalogInsert) {
            Err(KernelError::Storage(
                "injected before artifact upload".into(),
            ))
        } else {
            Ok(())
        }
    }));
    let first = build_collection_direct(
        &fixture.context,
        &fixture.pg,
        &fixture.collection,
        DIRECT_MAX_CHARS,
        WATERMARK,
    )
    .await
    .unwrap_err();
    assert!(first
        .to_string()
        .contains("injected before artifact upload"));

    let reports = Arc::new(BuildReports::default());
    fixture.pg = fixture.pg.with_index_build_observer(reports.clone());
    fixture.context.node_id = "other-direct-node".into();
    fixture.context.faults = None;
    let result = fixture.build(DIRECT_MAX_CHARS).await;
    assert!(
        matches!(result.artifact, MirrorOutcome::AlreadyRunning { owner_node_id } if owner_node_id == owner)
    );
    assert!(!result.committed);
    let report = reports.take(IndexBuildKind::Direct, IndexBuildOutcome::Deferred);
    assert_eq!(
        report.sources,
        SourceOutcomes {
            intended: 1,
            reused: 1,
            ..Default::default()
        }
    );
    assert_eq!(report.source_bytes, bytes.len() as u64);
    assert_eq!(report.committed_chunks, 0);
}

#[tokio::test]
async fn direct_metrics_record_failure_after_commit_without_completed_outcome() {
    use munarium_retrieval::mirror::BuildPhase;
    let Some(mut fixture) = Fixture::new(b"Fictional harbor notes.").await else {
        return;
    };
    let reports = Arc::new(BuildReports::default());
    fixture.pg = fixture.pg.with_index_build_observer(reports.clone());
    fixture.context.faults = Some(Arc::new(|phase| {
        if matches!(phase, BuildPhase::AfterLogicalCommit) {
            Err(KernelError::Storage("injected after logical commit".into()))
        } else {
            Ok(())
        }
    }));
    let result = build_collection_direct(
        &fixture.context,
        &fixture.pg,
        &fixture.collection,
        400,
        WATERMARK,
    )
    .await;
    assert!(result
        .unwrap_err()
        .to_string()
        .contains("injected after logical commit"));
    let report = reports.take(IndexBuildKind::Direct, IndexBuildOutcome::Failed);
    assert_eq!(
        report.sources,
        SourceOutcomes {
            intended: 1,
            indexed: 1,
            ..Default::default()
        }
    );
    assert_eq!(report.committed_chunks, 1);
    assert_eq!(
        report.phases[IndexBuildPhase::Seal as usize],
        Duration::ZERO
    );
}

#[tokio::test]
async fn exact_direct_recipe_binds_max_chars_even_when_chunks_match() {
    let Some(fixture) = Fixture::new(b"Fictional harbor notes.").await else {
        return;
    };
    fixture
        .put("notes.md", "text/markdown", "écho\n\nécho".as_bytes())
        .await;
    let build = async |limit| {
        build_collection_direct(
            &fixture.context,
            &fixture.pg.clone().with_exact_spans(limit),
            &fixture.collection,
            limit,
            WATERMARK,
        )
        .await
        .unwrap()
    };
    let a = build(400).await;
    let b = build(2000).await;
    assert_ne!(a.index_version_id, b.index_version_id);
    assert_eq!(
        fixture.texts(&a.index_version_id).await,
        fixture.texts(&b.index_version_id).await
    );
    assert_eq!(a.version.manifest["chunker"], "exact@1");
    assert_eq!(b.version.manifest["max_chars"], 2000);
    assert_ne!(
        fixture.published_spec(&a).await.extractor.version,
        fixture.published_spec(&b).await.extractor.version
    );
    let coverage = fixture
        .pg
        .index_location_coverage(&a.index_version_id)
        .await
        .unwrap();
    assert_eq!(coverage["status"], "incomplete");
    assert_eq!(coverage["invalid_sources"], 0);
    assert_eq!(coverage["located_chunks"], 2);

    let pg = fixture.pg.clone().with_exact_spans(400);
    let mut prepared = pg
        .extract_collection_prepared(&fixture.collection, 400)
        .await
        .unwrap();
    let c = prepared
        .chunks
        .iter_mut()
        .find(|c| c.source_path == "notes.md")
        .unwrap();
    c.metadata["location"]["utf8_start"] = serde_json::json!(9999);
    let err = pg
        .commit_prepared_index(
            &fixture.collection,
            "forged-ix3",
            &a.version.manifest,
            WATERMARK,
            &prepared,
        )
        .await
        .unwrap_err();
    assert!(err.to_string().contains("differ from their source outcome"));
    assert!(fixture.pg.index_version_by_id("forged-ix3").await.is_err());

    let mut prepared = pg
        .extract_collection_prepared(&fixture.collection, 400)
        .await
        .unwrap();
    prepared
        .chunks
        .iter_mut()
        .find(|c| c.source_path == "notes.md")
        .unwrap()
        .source_path = PATH.into();
    let err = pg
        .commit_prepared_index(
            &fixture.collection,
            "foreign-ix3",
            &a.version.manifest,
            WATERMARK,
            &prepared,
        )
        .await
        .unwrap_err();
    assert!(err.to_string().contains("pinned source"));
    assert!(fixture.pg.index_version_by_id("foreign-ix3").await.is_err());
}

#[tokio::test]
async fn exact_spool_publishes_the_same_chunks_and_receipts_as_memory() {
    assert_exact_spool_equivalence(false).await;
}

#[tokio::test]
async fn reuse_recipe_exact_spool_publishes_the_same_chunks_and_receipts_as_memory() {
    assert_exact_spool_equivalence(true).await;
}

async fn assert_exact_spool_equivalence(reuse: bool) {
    use munarium_retrieval::{direct::DirectSpoolLimits, Retrieval, RetrievalMode};
    use munarium_store_pg::jobs::{BuildJobs, JobFence};

    let Some(fixture) = Fixture::new(b"Fictional harbor notes.").await else {
        return;
    };
    fixture
        .put("ledger.csv", "text/csv", b"Berth,Status\n12,Open")
        .await;
    let tenant = fixture.context.catalog.tenant_id();
    let job = format!("ix3-spool-{}", uuid::Uuid::new_v4().simple());
    sqlx::query(
        "INSERT INTO index_build_jobs
         (tenant_id,job_id,kind,scope_kind,scope_id,state,claimed_by,claimed_at,attempts,requested_by)
         VALUES ($1,$2,'direct','collection',$3,'running',$4,'infinity',1,'test')",
    )
    .bind(tenant).bind(&job).bind(&fixture.collection).bind(&fixture.context.node_id)
    .execute(fixture.pg.pool()).await.unwrap();
    let mut context = fixture.context.clone();
    context.job_fence = Some(JobFence {
        tenant_id: tenant.into(),
        job_id: job.clone(),
        node_id: context.node_id.clone(),
        generation: 1,
    });
    let limits = DirectSpoolLimits::new(2, 1024 * 1024, 1024 * 1024).unwrap();
    let reports = Arc::new(BuildReports::default());
    let retrieval = Retrieval::new(
        fixture
            .pg
            .clone()
            .with_index_build_observer(reports.clone()),
        RetrievalMode::Postgres,
    )
    .with_exact_spans(400)
    .with_extraction_reuse(reuse);
    let first = retrieval
        .build_collection_direct_with_limits(
            &context,
            &fixture.collection,
            400,
            WATERMARK,
            Some(limits),
        )
        .await
        .unwrap();
    assert!(first.committed);
    let report = reports.take(IndexBuildKind::DirectSpool, IndexBuildOutcome::Completed);
    assert_eq!(
        report.sources,
        SourceOutcomes {
            intended: 2,
            indexed: 2,
            ..Default::default()
        }
    );
    assert_eq!(
        report.committed_chunks,
        fixture.texts(&first.index_version_id).await.len() as u64
    );
    use IndexBuildPhase::{Prepare, Publish, Seal, SpoolSync, Stage};
    assert_phases(&report, &[Prepare, Stage, SpoolSync, Seal, Publish]);
    let coverage = fixture
        .pg
        .index_location_coverage(&first.index_version_id)
        .await
        .unwrap();
    assert_eq!(coverage["located_chunks"], 4);
    assert_eq!(coverage["invalid_sources"], 0);
    assert_eq!(coverage["source_outcomes"], 2);
    let second = retrieval
        .build_collection_direct_with_limits(
            &fixture.context,
            &fixture.collection,
            400,
            WATERMARK,
            None,
        )
        .await
        .unwrap();
    assert!(!second.committed);
    let report = reports.take(IndexBuildKind::Direct, IndexBuildOutcome::AlreadyBuilt);
    assert_eq!(
        report.sources,
        SourceOutcomes {
            intended: 2,
            reused: 2,
            ..Default::default()
        }
    );
    assert_eq!(report.source_bytes == 0, reuse);
    assert_eq!(first.index_version_id, second.index_version_id);
    if reuse {
        let third = retrieval
            .with_exact_spans(200)
            .build_collection_direct_with_limits(
                &context,
                &fixture.collection,
                200,
                WATERMARK,
                Some(limits.with_seal_bytes(1024 * 1024).unwrap()),
            )
            .await
            .unwrap();
        assert!(third.committed);
        let report = reports.take(IndexBuildKind::DirectSpool, IndexBuildOutcome::Completed);
        assert_eq!(
            report.sources,
            SourceOutcomes {
                intended: 2,
                cache_hit: 2,
                ..Default::default()
            }
        );
        assert_eq!(report.source_bytes, 0);
        assert_eq!(
            report.committed_chunks,
            fixture.texts(&third.index_version_id).await.len() as u64
        );
        assert_phases(&report, &[IndexBuildPhase::Cache, SpoolSync, Seal]);
    }
    let MirrorOutcome::Published { artifact_id, .. } = first.artifact else {
        panic!("cold spooled build must publish");
    };
    assert!(matches!(second.artifact,
        MirrorOutcome::AlreadyBuilt { artifact_id: id } | MirrorOutcome::Converged { artifact_id: id }
            if id == artifact_id
    ));
    assert!(BuildJobs::new(fixture.pg.pool().clone())
        .cancel(tenant, &job)
        .await
        .unwrap());
}

#[tokio::test]
async fn reuse_recipe_separates_direct_versions_and_artifacts_by_effective_limit() {
    let text = format!(
        "{}\n\n{}",
        "Fictional harbor notes. ".repeat(12).trim_end(),
        "Fictional orchard notes. ".repeat(12).trim_end()
    );
    let Some(mut fixture) = Fixture::new(text.as_bytes()).await else {
        return;
    };
    fixture.pg = fixture.pg.with_extraction_reuse(true);
    let first = fixture.build(DIRECT_MAX_CHARS).await;
    let later = fixture.build(RUNBOOK_MAX_CHARS).await;
    assert_ne!(first.index_version_id, later.index_version_id);
    for (build, limit, count) in [(first, DIRECT_MAX_CHARS, 2), (later, RUNBOOK_MAX_CHARS, 1)] {
        assert!(build.committed);
        assert_eq!(build.version.manifest["max_chars"], limit);
        let spec = fixture.published_spec(&build).await;
        assert_eq!(spec.chunker.version, CHUNKER_VERSION);
        assert_eq!(spec.chunker.params["max_chars"], Param::Int(limit as i64));
        assert_eq!(fixture.texts(&build.index_version_id).await.len(), count);
        assert!(
            matches!(build.artifact, MirrorOutcome::Published { chunks, .. } if chunks == count as u64)
        );
        let rows = fixture
            .context
            .catalog
            .artifacts_for_version(&build.index_version_id)
            .await
            .unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].state, ArtifactState::Verified);
    }
}

#[tokio::test]
async fn reuse_recipe_binds_exact_chunker_and_its_effective_limit() {
    let Some(mut fixture) = Fixture::new(b"Fictional harbor notes.").await else {
        return;
    };
    fixture.pg = fixture.pg.with_extraction_reuse(true);
    let para = fixture.build(DIRECT_MAX_CHARS).await;
    fixture.pg = fixture.pg.with_exact_spans(80);
    let exact = fixture.build(DIRECT_MAX_CHARS).await;
    let spec = fixture.published_spec(&exact).await;
    assert_ne!(para.index_version_id, exact.index_version_id);
    assert_eq!(spec.chunker.name, "exact");
    assert_eq!(spec.chunker.version, "exact@1");
    assert_eq!(spec.chunker.params["max_chars"], Param::Int(80));
    assert_eq!(exact.version.manifest["max_chars"], 80);
    fixture.pg = fixture.pg.with_exact_spans(81);
    let changed = fixture.build(DIRECT_MAX_CHARS).await;
    assert_ne!(exact.index_version_id, changed.index_version_id);
    assert_eq!(
        fixture.published_spec(&changed).await.chunker.params["max_chars"],
        Param::Int(81)
    );
}

#[tokio::test]
async fn a_document_date_selects_a_direct_version_and_its_range_facts() {
    let bytes = b"Fictional harbor notes.";
    let Some(fixture) = Fixture::new(bytes).await else {
        return;
    };
    let pg = &fixture.pg;
    let dates = munarium_retrieval_pg::DocumentDates {
        from: Some("2026-03-31".into()),
        to: None,
    };
    let (collection, dates) = (&fixture.collection, &dates);
    let matching = |id: String| async move {
        let filter = pg
            .source_filter(collection, &id, &[], &[], None, Some(dates))
            .await?;
        pg.matching_sources(collection, &id, &filter).await
    };
    let put = |date: Option<&'static str>| async move {
        pg.put_dated_source("", "text/plain", PATH, Some("para"), date, bytes)
            .await
            .unwrap()
            .source_id
    };

    // A version from a release without dates. It says so until a build has
    // looked at the dates. That build changes nothing else.
    let undated = fixture.build(DIRECT_MAX_CHARS).await.index_version_id;
    sqlx::query("UPDATE index_versions SET filter_dates_recorded=false WHERE id=$1")
        .bind(&undated)
        .execute(pg.pool())
        .await
        .unwrap();
    let refused = matching(undated.clone()).await.unwrap_err().to_string();
    assert!(refused.contains("document date"), "{refused}");
    let replay = fixture.build(DIRECT_MAX_CHARS).await;
    assert_eq!(
        (replay.index_version_id.as_str(), replay.committed),
        (undated.as_str(), false)
    );
    assert!(matching(undated.clone()).await.unwrap().is_empty());

    let source = put(Some("2026-03-31")).await;
    let dated = fixture.build(DIRECT_MAX_CHARS).await;
    assert!(dated.committed);
    let spec = fixture.published_spec(&dated).await;
    assert!(spec.extractor.config.contains_key("document_dates_sha256"));
    assert_eq!(
        matching(dated.index_version_id.clone()).await.unwrap(),
        [source]
    );

    put(Some("2026-03-30")).await;
    let earlier = fixture.build(DIRECT_MAX_CHARS).await;
    assert!(earlier.committed);
    assert!(matching(earlier.index_version_id).await.unwrap().is_empty());
    // The applied date of a version stays. Without a date the first one is back.
    assert_eq!(matching(dated.index_version_id).await.unwrap().len(), 1);
    put(None).await;
    assert_eq!(
        fixture.build(DIRECT_MAX_CHARS).await.index_version_id,
        undated
    );
}

#[tokio::test]
async fn characterizes_current_direct_max_chars_artifact_collision() {
    let short = "Fictional harbor notes. ".repeat(12);
    let long = "Fictional orchard notes. ".repeat(12);
    let text = format!("{}\n\n{}", short.trim_end(), long.trim_end());
    let Some(fixture) = Fixture::new(text.as_bytes()).await else {
        return;
    };

    let first = fixture.build(DIRECT_MAX_CHARS).await;
    assert!(first.committed);
    assert!(first.index_version_id.starts_with("idx2-"));
    let spec = fixture.published_spec(&first).await;
    assert_eq!(spec.chunker.version, CHUNKER_VERSION);
    assert!(
        spec.chunker.params.is_empty(),
        "current direct spec records no chunker parameters"
    );
    assert!(
        spec.extractor.config.is_empty(),
        "current direct spec records extractor settings via its version and outcomes"
    );
    assert_eq!(spec.extractor.version, fixture.pg.extractor_version());

    let later = fixture.build(RUNBOOK_MAX_CHARS).await;
    assert_eq!(
        later.index_version_id, first.index_version_id,
        "current direct spec omits effective max_chars"
    );
    assert!(!later.committed);
    assert_eq!(first.version.manifest["max_chars"], DIRECT_MAX_CHARS);
    assert_eq!(later.version.manifest["max_chars"], DIRECT_MAX_CHARS);
    assert_eq!(
        fixture.texts(&later.index_version_id).await,
        [short.trim_end(), long.trim_end()]
    );

    // Current defect: a changed observed chunk count moves the artifact plan to a new
    // hash while the logical ID still selects the first build's PostgreSQL rows.
    let MirrorOutcome::Published {
        artifact_id: first_artifact,
        chunks: 2,
        ..
    } = &first.artifact
    else {
        panic!(
            "expected the original two-chunk publication, got {:?}",
            first.artifact
        );
    };
    let MirrorOutcome::Published {
        artifact_id: conflicting_artifact,
        chunks: 1,
        ..
    } = &later.artifact
    else {
        panic!(
            "expected the conflicting one-chunk publication, got {:?}",
            later.artifact
        );
    };
    assert_ne!(first_artifact, conflicting_artifact);
    assert_eq!(fixture.published_spec(&later).await, spec);
    let artifacts = fixture
        .context
        .catalog
        .artifacts_for_version(&first.index_version_id)
        .await
        .unwrap();
    assert_eq!(artifacts.len(), 2);
    assert!(artifacts
        .iter()
        .all(|row| row.state == ArtifactState::Verified));
    assert!(artifacts
        .iter()
        .any(|row| row.artifact_id == *first_artifact));
    assert!(artifacts
        .iter()
        .any(|row| row.artifact_id == *conflicting_artifact));
    assert_ne!(
        artifacts[0].artifact_plan_sha256,
        artifacts[1].artifact_plan_sha256
    );

    let cold = Fixture::new(text.as_bytes()).await.unwrap();
    let first_at_2000 = cold.build(RUNBOOK_MAX_CHARS).await;
    assert!(first_at_2000.committed);
    assert_eq!(
        first_at_2000.version.manifest["max_chars"],
        RUNBOOK_MAX_CHARS
    );
    assert_eq!(cold.texts(&first_at_2000.index_version_id).await, [text]);

    // Verify the canonical model hashes a new version/setting when the builder supplies it.
    let mut changed = spec.clone();
    changed.chunker.version.push_str("-test");
    assert_ne!(changed.index_version_id().unwrap(), first.index_version_id);
    let mut with_limit = spec;
    with_limit
        .chunker
        .params
        .insert("max_chars".into(), Param::Int(DIRECT_MAX_CHARS as i64));
    let explicit_direct = with_limit.index_version_id().unwrap();
    with_limit
        .chunker
        .params
        .insert("max_chars".into(), Param::Int(RUNBOOK_MAX_CHARS as i64));
    assert_ne!(explicit_direct, with_limit.index_version_id().unwrap());
}

#[tokio::test]
async fn characterizes_media_type_and_extraction_outcomes_in_the_current_direct_spec() {
    let bytes = b"Fictional harbor notes.";
    let Some(fixture) = Fixture::new(bytes).await else {
        return;
    };
    // Keep at least one extractable source after declaring the trial source as a PDF.
    fixture
        .put(
            "identity/control",
            "text/plain",
            b"Fictional control notes.",
        )
        .await;
    let first = fixture.build(DIRECT_MAX_CHARS).await;
    let baseline = fixture.published_spec(&first).await;

    fixture.put(PATH, "text/markdown", bytes).await;
    let later = fixture.build(DIRECT_MAX_CHARS).await;
    assert!(later.committed);
    assert_ne!(first.index_version_id, later.index_version_id);
    let markdown = fixture.published_spec(&later).await;
    let mut expected = baseline;
    expected
        .sources
        .iter_mut()
        .find(|source| source.logical_path == PATH)
        .unwrap()
        .media_type = "text/markdown".into();
    assert_eq!(
        markdown, expected,
        "only media type changed, with identical extraction outcomes"
    );

    fixture.put(PATH, "application/pdf", bytes).await;
    let invalid_pdf = fixture.build(DIRECT_MAX_CHARS).await;
    let spec = fixture.published_spec(&invalid_pdf).await;
    let source = spec
        .sources
        .iter()
        .find(|source| source.logical_path == PATH)
        .unwrap();
    let outcome = spec
        .extractor
        .per_source
        .iter()
        .find(|outcome| outcome.source_id == source.source_id)
        .unwrap();
    assert_eq!(outcome.outcome, ExtractionStatus::Failed);
    assert!(outcome.extracted_text_sha256.is_none());

    // Undo just the MIME change in the recorded spec to isolate the effect of the outcome.
    let mut changed_outcome = spec;
    changed_outcome.sources = markdown.sources;
    assert_ne!(
        changed_outcome.index_version_id().unwrap(),
        later.index_version_id
    );
}

struct OfflineOcr {
    name: &'static str,
    text: &'static str,
}

#[async_trait::async_trait]
impl DocumentIntelligence for OfflineOcr {
    fn supports(&self, media_type: &str) -> bool {
        media_type == "application/pdf"
    }

    fn id(&self) -> &'static str {
        self.name
    }

    async fn analyze(
        &self,
        _media_type: &str,
        _bytes: &[u8],
    ) -> munarium_core::Result<AnalyzedDocument> {
        Ok(AnalyzedDocument {
            text: self.text.into(),
            pages_analyzed: 1,
            provider_fingerprint: self.name.into(),
        })
    }
}

#[tokio::test]
async fn characterizes_current_direct_spec_hashing_ocr_output_without_provider_identity() {
    let bytes = b"Fictional notes with no PDF structure.";
    let Some(mut fixture) = Fixture::new(bytes).await else {
        return;
    };
    fixture.put(PATH, "application/pdf", bytes).await;

    let pg = fixture.pg.clone();
    let provider =
        |name, text| Some(Arc::new(OfflineOcr { name, text }) as Arc<dyn DocumentIntelligence>);
    let recovered = "Recovered harbor notes.";
    fixture.pg = pg.clone().with_doc_intel(provider("ocr-a", recovered));
    let first = fixture.build(DIRECT_MAX_CHARS).await;
    let first_spec = fixture.published_spec(&first).await;
    assert_eq!(
        first_spec.extractor.per_source[0].outcome,
        ExtractionStatus::Extracted
    );
    assert_eq!(
        first_spec.extractor.per_source[0].method.as_deref(),
        Some("ocr")
    );

    fixture.pg = pg.clone().with_doc_intel(provider("ocr-b", recovered));
    let same_text = fixture.build(DIRECT_MAX_CHARS).await;
    assert_eq!(
        same_text.index_version_id, first.index_version_id,
        "current spec omits provider identity when the outcome matches"
    );
    assert!(!same_text.committed);
    assert!(
        matches!(
            (&first.artifact, &same_text.artifact),
            (MirrorOutcome::Published { artifact_id: original, .. }, MirrorOutcome::AlreadyBuilt { artifact_id: reused })
                if original == reused
        ),
        "same extraction and chunk count reuse the published artifact, got {:?}",
        same_text.artifact
    );

    fixture.pg = pg.with_doc_intel(provider("ocr-b", "Recovered orchard notes."));
    let different_text = fixture.build(DIRECT_MAX_CHARS).await;
    let mut new_spec = fixture.published_spec(&different_text).await;
    assert_ne!(different_text.index_version_id, first.index_version_id);
    let digest = &mut new_spec.extractor.per_source[0].extracted_text_sha256;
    let first_digest = &first_spec.extractor.per_source[0].extracted_text_sha256;
    assert!(digest.is_some() && first_digest.is_some());
    assert_ne!(&*digest, first_digest);
    *digest = first_digest.clone();
    assert_eq!(
        new_spec, first_spec,
        "only the recorded extraction digest changed"
    );
}

struct FailedPdf(FailureClass);

impl TextExtractor for FailedPdf {
    fn media_types(&self) -> &[&str] {
        &["application/pdf"]
    }

    fn id(&self) -> &'static str {
        "ix2-test-pdf@1"
    }

    fn extract(&self, _bytes: &[u8]) -> munarium_core::Result<Extracted> {
        Ok(Extracted::failed(
            ExtractionMethod::PdfTextLayer,
            self.0,
            "synthetic PDF failure",
        ))
    }
}

fn with_failed_pdf(
    pg: &PgRetrieval,
    failure: FailureClass,
    policy: IsolatedPdfPolicy,
) -> PgRetrieval {
    let registry = ExtractorRegistry::with_extractors(vec![Box::new(FailedPdf(failure))]);
    pg.clone()
        .with_extractors(Arc::new(registry.with_isolated_policy(policy)))
}

#[tokio::test]
async fn characterizes_direct_extractor_profile_and_limits() {
    let Some(mut fixture) = Fixture::new(b"Fictional harbor notes.").await else {
        return;
    };
    let pg = fixture.pg.clone();
    let attach = |limits| {
        let extractor = IsolatedPdfExtractor::from_current_exe(limits).unwrap();
        pg.clone().with_extractors(Arc::new(
            ExtractorRegistry::new().with_isolated_pdf(extractor),
        ))
    };
    let baseline = fixture.build(DIRECT_MAX_CHARS).await;
    let mut legacy_spec = fixture.published_spec(&baseline).await;

    // A text source isolates the extractor descriptor from the extraction outcome.
    let limits = IsolatedPdfLimits::DEFAULT_PROFILE;
    fixture.pg = attach(limits);
    let isolated = fixture.build(DIRECT_MAX_CHARS).await;
    let isolated_spec = fixture.published_spec(&isolated).await;
    assert_ne!(isolated.index_version_id, baseline.index_version_id);
    assert_ne!(
        isolated_spec.extractor.version,
        legacy_spec.extractor.version
    );
    legacy_spec
        .extractor
        .version
        .clone_from(&isolated_spec.extractor.version);
    assert_eq!(isolated_spec, legacy_spec);

    for (setting, changed) in [
        (
            "memory",
            IsolatedPdfLimits {
                memory_bytes: limits.memory_bytes + 1024,
                ..limits
            },
        ),
        (
            "CPU",
            IsolatedPdfLimits {
                cpu_seconds: limits.cpu_seconds + 1,
                ..limits
            },
        ),
        (
            "wall clock",
            IsolatedPdfLimits {
                wall_clock: limits.wall_clock + Duration::from_secs(1),
                ..limits
            },
        ),
        (
            "output cap",
            IsolatedPdfLimits {
                max_output_bytes: limits.max_output_bytes + 1,
                ..limits
            },
        ),
    ] {
        fixture.pg = attach(changed);
        let built = fixture.build(DIRECT_MAX_CHARS).await;
        let spec = fixture.published_spec(&built).await;
        assert_ne!(
            built.index_version_id, isolated.index_version_id,
            "{setting}"
        );
        assert_ne!(
            spec.extractor.version, isolated_spec.extractor.version,
            "{setting}"
        );
        let mut expected = isolated_spec.clone();
        expected
            .extractor
            .version
            .clone_from(&spec.extractor.version);
        assert_eq!(
            spec, expected,
            "only the extractor descriptor changed for {setting}"
        );
    }

    for (setting, changed) in [
        (
            "concurrency",
            IsolatedPdfLimits {
                max_concurrent: limits.max_concurrent + 1,
                ..limits
            },
        ),
        (
            "queue wait",
            IsolatedPdfLimits {
                queue_wait: limits.queue_wait + Duration::from_secs(1),
                ..limits
            },
        ),
    ] {
        fixture.pg = attach(changed);
        let built = fixture.build(DIRECT_MAX_CHARS).await;
        assert_eq!(
            built.index_version_id, isolated.index_version_id,
            "{setting}"
        );
        assert!(
            matches!(built.artifact, MirrorOutcome::AlreadyBuilt { .. }),
            "{setting}"
        );
    }
}

#[tokio::test]
async fn characterizes_direct_ocr_escalation_by_recorded_outcome() {
    let Some(mut fixture) = Fixture::new(b"Fictional control notes.").await else {
        return;
    };
    fixture
        .put("identity/trial.pdf", "application/pdf", b"%PDF-1.4")
        .await;
    let pg = fixture.pg.clone();
    let configure = |escalate_over_budget| {
        with_failed_pdf(
            &pg,
            FailureClass::OverBudget(Budget::Output),
            IsolatedPdfPolicy {
                escalate_over_budget,
                ..Default::default()
            },
        )
    };
    let provider = Arc::new(OfflineOcr {
        name: "ocr-a",
        text: "Recovered harbor notes.",
    });
    fixture.pg = configure(false).with_doc_intel(Some(provider.clone()));
    let first = fixture.build(DIRECT_MAX_CHARS).await;
    let first_spec = fixture.published_spec(&first).await;
    assert_eq!(
        fixture.texts(&first.index_version_id).await,
        ["Fictional control notes."]
    );

    fixture.pg = configure(true);
    let no_provider = fixture.build(DIRECT_MAX_CHARS).await;
    assert_eq!(no_provider.index_version_id, first.index_version_id);
    assert!(matches!(
        no_provider.artifact,
        MirrorOutcome::AlreadyBuilt { .. }
    ));

    fixture.pg = configure(true).with_doc_intel(Some(provider));
    let escalated = fixture.build(DIRECT_MAX_CHARS).await;
    let escalated_spec = fixture.published_spec(&escalated).await;
    assert_ne!(escalated.index_version_id, first.index_version_id);
    assert_eq!(
        escalated_spec.extractor.version,
        first_spec.extractor.version
    );
    assert!(escalated_spec
        .extractor
        .per_source
        .iter()
        .any(|outcome| outcome.outcome == ExtractionStatus::Extracted
            && outcome.method.as_deref() == Some("ocr")));
}

#[tokio::test]
async fn characterizes_direct_refusal_when_deferred_policy_changes_to_fail() {
    let Some(mut fixture) = Fixture::new(b"Fictional control notes.").await else {
        return;
    };
    fixture
        .put("identity/trial.pdf", "application/pdf", b"%PDF-1.4")
        .await;
    let pg = fixture.pg.clone();
    let configure = |deferred| {
        with_failed_pdf(
            &pg,
            FailureClass::Deferred,
            IsolatedPdfPolicy {
                deferred,
                ..Default::default()
            },
        )
    };
    fixture.pg = configure(DeferredPolicy::Skip);
    let skipped = fixture.build(DIRECT_MAX_CHARS).await;
    let spec = fixture.published_spec(&skipped).await;
    assert_eq!(
        fixture.texts(&skipped.index_version_id).await,
        ["Fictional control notes."]
    );
    assert!(spec
        .extractor
        .per_source
        .iter()
        .any(|outcome| outcome.outcome == ExtractionStatus::Failed));

    fixture.pg = configure(DeferredPolicy::Fail);
    assert_eq!(fixture.pg.extractor_version(), spec.extractor.version);
    let error = build_collection_direct(
        &fixture.context,
        &fixture.pg,
        &fixture.collection,
        DIRECT_MAX_CHARS,
        WATERMARK,
    )
    .await
    .unwrap_err();
    assert!(
        matches!(error, KernelError::ExtractionDeferred(_)),
        "{error:?}"
    );
}

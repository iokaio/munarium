// SPDX-License-Identifier: Apache-2.0
//! PostgreSQL and filesystem acceptance cases for IX-1 direct preparation.

use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use munarium_core::sources::{SourceKey, SourceStore};
use munarium_core::{KernelError, Result};
use munarium_extract::{Extracted, ExtractionMethod, ExtractorRegistry, TextExtractor};
use munarium_retrieval_pg::direct::{reclaim_direct_spools, DirectSpoolLimits, SpooledBuild};
use munarium_retrieval_pg::index_build_metrics::{
    IndexBuildKind, IndexBuildMetrics, IndexBuildObserver, IndexBuildOutcome, IndexBuildPhase,
    SourceOutcomes,
};
use munarium_retrieval_pg::{Cancellation, PgRetrieval, PgSourceStore};
use munarium_store_pg::job_failure::{classify, JobFailureCode};
use munarium_store_pg::jobs::{BuildJobs, JobFence};
use munarium_store_pg::PgStore;
use serde_json::{json, Value};
use tokio::sync::Notify;

struct Fixture {
    pg: PgRetrieval,
    collection: String,
    fence: JobFence,
    first_path: String,
    root: PathBuf,
}

impl Fixture {
    async fn new() -> Option<Self> {
        let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
            eprintln!("SKIPPED: MUNARIUM_TEST_DATABASE_URL is unset");
            return None;
        };
        let id = uuid::Uuid::new_v4().simple();
        let tenant = format!("direct-spool-{id}");
        let store = PgStore::connect(&url, &tenant).await.unwrap();
        let pg = PgRetrieval::new(store.pool().clone(), &tenant);
        let collection = pg
            .ensure_collection("spool-fixture", "test@1", 0, &[], None)
            .await
            .unwrap()
            .id;
        let mut sources = Vec::new();
        for (path, text) in [
            ("first.txt", "écho café\n\nécho café\n\nsmall cap"),
            ("second.txt", "écho rain\n\nwindow test\n\nthird"),
        ] {
            let (id, _, _) = pg
                .put_source("", "text/plain", path, None, text.as_bytes())
                .await
                .unwrap();
            pg.bind_source(&collection, &id, None).await.unwrap();
            sources.push((id, path));
        }
        sources.sort_unstable();
        let job_id = format!("bjob-spool-{id}");
        sqlx::query(
            "INSERT INTO index_build_jobs
                (tenant_id, job_id, kind, scope_kind, scope_id, state, claimed_by,
                 claimed_at, attempts, requested_by)
             VALUES ($1, $2, 'direct', 'collection', $3, 'running', 'spool-test',
                     'infinity', 1, 'test')",
        )
        .bind(&tenant)
        .bind(&job_id)
        .bind(&collection)
        .execute(pg.pool())
        .await
        .unwrap();
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target")
            .join(format!("direct-spool-{id}"));
        Some(Self {
            pg,
            collection,
            fence: JobFence {
                tenant_id: tenant,
                job_id,
                node_id: "spool-test".into(),
                generation: 1,
            },
            first_path: sources[0].1.into(),
            root,
        })
    }

    fn with_before_read<F, Fut>(&self, before_read: F) -> PgRetrieval
    where
        F: Fn(SourceKey) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<()>> + Send,
    {
        let pool = self.pg.pool().clone();
        let store = ControlledReads {
            pg: PgSourceStore::new(pool.clone()),
            before_read,
        };
        PgRetrieval::with_source_store(pool, &self.fence.tenant_id, Arc::new(store))
    }

    async fn prepare(&self, limits: DirectSpoolLimits) -> Result<SpooledBuild> {
        self.pg
            .extract_collection_spooled(
                &self.collection,
                11,
                self.root.clone(),
                limits,
                &self.fence,
                &Cancellation::new(),
                |_, _| async { Ok(()) },
            )
            .await
    }

    fn spool_dir(&self) -> PathBuf {
        self.root.join("direct-spool-v1")
    }

    fn attempts(&self) -> Vec<PathBuf> {
        std::fs::read_dir(self.spool_dir())
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p.is_dir())
            .collect()
    }

    async fn assert_no_publication(&self) {
        for table in [
            "index_versions",
            "index_version_job_commits",
            "chunk_provenance",
            "index_lexeme_frequency",
        ] {
            let count: i64 = sqlx::query_scalar(&format!(
                "SELECT count(*) FROM {table} WHERE tenant_id = $1"
            ))
            .bind(&self.fence.tenant_id)
            .fetch_one(self.pg.pool())
            .await
            .unwrap();
            assert_eq!(count, 0, "unexpected rows in {table}");
        }
        let count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM sources WHERE tenant_id = $1 AND extraction_status IS NOT NULL",
        )
        .bind(&self.fence.tenant_id)
        .fetch_one(self.pg.pool())
        .await
        .unwrap();
        assert_eq!(count, 0, "aborted work did not write source metadata");
    }

    async fn finish(&self) {
        BuildJobs::new(self.pg.pool().clone())
            .cancel(&self.fence.tenant_id, &self.fence.job_id)
            .await
            .unwrap();
        assert!(self.attempts().is_empty());
        std::fs::remove_file(self.spool_dir().join("reclaim.lock")).unwrap();
        std::fs::remove_dir(self.spool_dir()).unwrap();
        std::fs::remove_dir(&self.root).unwrap();
    }

    async fn rows(&self, index: &str) -> (Vec<Value>, Vec<Value>) {
        let chunks = sqlx::query_scalar(
            "SELECT jsonb_build_array(c.chunk_id, c.source_id, c.source_hash, c.ordinal,
                                      c.text, c.embedding::text, p.source_path, p.metadata)
               FROM collection_chunks c JOIN chunk_provenance p
                 ON p.tenant_id = c.tenant_id AND p.index_version_id = c.index_version_id
                AND p.chunk_id = c.chunk_id
              WHERE c.tenant_id = $1 AND c.index_version_id = $2 AND c.collection_id = $3
              ORDER BY c.source_id, c.ordinal",
        )
        .persistent(false)
        .bind(&self.fence.tenant_id)
        .bind(index)
        .bind(&self.collection)
        .fetch_all(self.pg.pool())
        .await
        .unwrap();
        let frequencies = sqlx::query_scalar(
            "SELECT jsonb_build_array(lexeme, ndoc, nchunks) FROM index_lexeme_frequency
              WHERE tenant_id = $1 AND index_version_id = $2 ORDER BY lexeme",
        )
        .bind(&self.fence.tenant_id)
        .bind(index)
        .fetch_all(self.pg.pool())
        .await
        .unwrap();
        (chunks, frequencies)
    }
}

fn limits() -> DirectSpoolLimits {
    DirectSpoolLimits::new(2, 2 * 1024 * 1024, 4 * 1024 * 1024).unwrap()
}

#[tokio::test]
async fn cached_csv_and_live_extraction_fit_the_same_spool_budget() {
    let Some(mut fixture) = Fixture::new().await else {
        return;
    };
    let csv = "x\n".repeat(4096);
    let (id, _, _) = fixture
        .pg
        .put_source("", "text/csv", "many.csv", None, csv.as_bytes())
        .await
        .unwrap();
    fixture
        .pg
        .bind_source(&fixture.collection, &id, None)
        .await
        .unwrap();
    let live = ExtractorRegistry::new().extract_located(
        "text/csv",
        "many.csv",
        csv.as_bytes(),
        &Cancellation::new(),
    );
    let output_bytes = live.coordinate_bytes() + live.extracted.text.capacity();
    // Enough room for the live allocation, but less than charging "CSV"
    // separately for every cell after a cache round trip.
    let limits = DirectSpoolLimits::new(1, 2 * (output_bytes + 4096), 16 * 1024 * 1024).unwrap();
    fixture.pg = fixture.pg.clone().with_exact_spans(64);
    drop(fixture.prepare(limits).await.unwrap());
    fixture.pg = fixture.pg.clone().with_extraction_reuse(true);
    drop(fixture.prepare(limits).await.unwrap());
    let has_cached_csv: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM extraction_cache_sources WHERE tenant_id=$1 AND source_id=$2)",
    )
    .bind(&fixture.fence.tenant_id)
    .bind(&id)
    .fetch_one(fixture.pg.pool())
    .await
    .unwrap();
    assert!(has_cached_csv);
    fixture.pg = fixture
        .with_before_read(|_| async {
            Err(KernelError::Storage(
                "warm spool fetched source bytes".into(),
            ))
        })
        .with_exact_spans(64)
        .with_extraction_reuse(true);
    drop(fixture.prepare(limits).await.unwrap());
    fixture.finish().await;
}

struct ControlledReads<F> {
    pg: PgSourceStore,
    before_read: F,
}

#[async_trait]
impl<F, Fut> SourceStore for ControlledReads<F>
where
    F: Fn(SourceKey) -> Fut + Send + Sync,
    Fut: Future<Output = Result<()>> + Send,
{
    async fn put(&self, key: &SourceKey, media_type: &str, bytes: &[u8]) -> Result<String> {
        self.pg.put(key, media_type, bytes).await
    }
    async fn get(&self, key: &SourceKey) -> Result<Vec<u8>> {
        self.pg.get(key).await
    }
    async fn get_bounded(&self, key: &SourceKey, max_bytes: usize) -> Result<Vec<u8>> {
        (self.before_read)(key.clone()).await?;
        self.pg.get_bounded(key, max_bytes).await
    }
    async fn exists(&self, key: &SourceKey) -> Result<bool> {
        self.pg.exists(key).await
    }
    async fn delete(&self, key: &SourceKey) -> Result<()> {
        self.pg.delete(key).await
    }
    fn backend_id(&self) -> &'static str {
        "pg"
    }
}

#[tokio::test]
async fn too_little_staging_space_stops_before_a_source_read() {
    let Some(mut f) = Fixture::new().await else {
        return;
    };
    let reads = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let called = reads.clone();
    f.pg = f.with_before_read(move |_| {
        called.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        async { Ok(()) }
    });
    // No supported volume can have this many bytes available to the builder.
    let result = f
        .prepare(DirectSpoolLimits::new(2, 1 << 20, u64::MAX).unwrap())
        .await;
    let stopped =
        matches!(&result, Err(KernelError::Storage(error)) if error.contains("staging space"));
    drop(result);
    f.assert_no_publication().await;
    f.finish().await;
    assert_eq!(reads.load(std::sync::atomic::Ordering::Relaxed), 0);
    assert!(stopped);
}

struct OrderedExtractor {
    plain: ExtractorRegistry,
    first_bytes: Vec<u8>,
    second_extracted: Arc<Notify>,
}

impl TextExtractor for OrderedExtractor {
    fn media_types(&self) -> &[&str] {
        &["application/x-spool-order"]
    }
    fn extract(&self, bytes: &[u8]) -> Result<Extracted> {
        let extracted = self.plain.extract("text/plain", bytes);
        if bytes != self.first_bytes.as_slice() {
            self.second_extracted.notify_one();
        }
        Ok(extracted)
    }
    fn id(&self) -> &'static str {
        "spool-order-test@1"
    }
}

#[tokio::test]
async fn reordered_extraction_preserves_every_prepared_and_committed_byte() {
    let Some(mut f) = Fixture::new().await else {
        return;
    };
    let serial =
        f.pg.extract_collection_prepared(&f.collection, 11)
            .await
            .unwrap();
    let key = SourceKey::new(&f.fence.tenant_id, &f.first_path, "").unwrap();
    let first_bytes = f.pg.source_store().get(&key).await.unwrap();
    let second_extracted = Arc::new(Notify::new());
    let first_path = f.first_path.clone();
    let wait_for_second = second_extracted.clone();
    let pg = f.with_before_read(move |key| {
        let wait = wait_for_second.clone();
        let is_first = key.path == first_path;
        async move {
            if is_first {
                wait.notified().await;
                // Let the second result reach the ordered buffer before releasing the first.
                tokio::time::sleep(std::time::Duration::from_millis(25)).await;
            }
            Ok(())
        }
    });
    sqlx::query("UPDATE sources SET media_type = 'application/x-spool-order' WHERE tenant_id = $1")
        .bind(&f.fence.tenant_id)
        .execute(f.pg.pool())
        .await
        .unwrap();
    let extractor = OrderedExtractor {
        plain: ExtractorRegistry::new(),
        first_bytes,
        second_extracted,
    };
    f.pg = pg.with_extractors(Arc::new(ExtractorRegistry::with_extractors(vec![
        Box::new(extractor),
    ])));
    let reports = Arc::new(Reports::default());
    f.pg = f.pg.with_index_build_observer(reports.clone());
    let mut timer = f.pg.index_build_timer(IndexBuildKind::DirectSpool);
    let mut checkpoints = Vec::new();
    let second_checkpoint = std::cell::Cell::new(std::time::Duration::ZERO);
    let spooled = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        f.pg.extract_collection_spooled_measured(
            &f.collection,
            11,
            f.root.clone(),
            limits(),
            &f.fence,
            &Cancellation::new(),
            |done, total| {
                checkpoints.push((done, total));
                let second_checkpoint = &second_checkpoint;
                async move {
                    if done == 1 {
                        let start = std::time::Instant::now();
                        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
                        second_checkpoint.set(start.elapsed());
                    }
                    Ok(())
                }
            },
            &mut timer,
        ),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(checkpoints, [(0, 2), (1, 2)]);
    drop(timer);
    let measured = reports.0.lock().unwrap()[0].phases[IndexBuildPhase::Plan as usize];
    assert!(
        measured >= second_checkpoint.get(),
        "the buffered source checkpoint belongs to plan"
    );
    let summary = spooled.summary();
    assert_eq!(serial.sources.len(), summary.sources.len());
    assert_eq!(serial.outcomes.len(), summary.outcomes.len());
    for (a, b) in serial.outcomes.iter().zip(summary.outcomes) {
        assert_eq!(
            (&a.source_id, a.status, &a.method, &a.extracted_text_sha256),
            (&b.source_id, b.status, &b.method, &b.extracted_text_sha256)
        );
    }
    let mut reader =
        f.pg.read_spooled_chunks(&spooled, &f.collection, &f.fence)
            .await
            .unwrap();
    for expected in &serial.chunks {
        let actual = reader.next_chunk().await.unwrap().unwrap();
        assert_eq!(
            serde_json::to_vec(&actual).unwrap(),
            serde_json::to_vec(expected).unwrap()
        );
        assert_eq!(
            actual
                .embedding
                .iter()
                .map(|n| n.to_bits())
                .collect::<Vec<_>>(),
            expected
                .embedding
                .iter()
                .map(|n| n.to_bits())
                .collect::<Vec<_>>()
        );
    }
    assert!(reader.next_chunk().await.unwrap().is_none());
    drop(reader);
    assert!(f
        .pg
        .commit_prepared_index(&f.collection, "serial", &json!({}), 1, &serial)
        .await
        .unwrap());
    assert!(f
        .pg
        .commit_spooled_index(&f.collection, "spooled", &json!({}), 1, &spooled, &f.fence)
        .await
        .unwrap());
    let rows = f.rows("serial").await;
    assert_eq!(rows.0.len(), serial.chunks.len());
    assert!(!rows.1.is_empty());
    assert_eq!(rows, f.rows("spooled").await);
    assert_eq!(
        f.pg.current_active_collection_index(&f.collection)
            .await
            .unwrap(),
        None
    );
    drop(spooled);
    f.finish().await;
}

#[tokio::test]
async fn source_replaced_after_snapshot_fails_and_retry_reads_only_new_hash() {
    let Some(f) = Fixture::new().await else {
        return;
    };
    // An equal-length replacement exercises SHA-256. A grown replacement
    // must reach the same snapshot check while there is room to read it.
    for grew in [false, true] {
        let original = f.pg.clone();
        let first_path = f.first_path.clone();
        let adapted = f.with_before_read(move |key| {
            let original = original.clone();
            let is_first = key.path == first_path;
            async move {
                if is_first {
                    let mut bytes = original.source_store().get(&key).await?;
                    if grew {
                        bytes.push(b'!');
                    } else {
                        bytes[0] = b'x';
                    }
                    original
                        .put_source("", "text/plain", &key.path, None, &bytes)
                        .await?;
                }
                Ok(())
            }
        });
        let result = adapted
            .extract_collection_spooled(
                &f.collection,
                11,
                f.root.clone(),
                limits(),
                &f.fence,
                &Cancellation::new(),
                |_, _| async { Ok(()) },
            )
            .await;
        assert!(
            matches!(result, Err(KernelError::Storage(message)) if message.contains("differs from direct-build snapshot")),
            "snapshot refusal for grown={grew}",
        );
        f.assert_no_publication().await;
        assert!(f.attempts().is_empty());
    }
    let retry = f.prepare(limits()).await.unwrap();
    let serial =
        f.pg.extract_collection_prepared(&f.collection, 11)
            .await
            .unwrap();
    assert_eq!(
        retry.summary().outcomes[0].extracted_text_sha256,
        serial.outcomes[0].extracted_text_sha256
    );
    assert_eq!(
        retry.summary().sources[0].content_hash,
        serial.sources[0].content_hash
    );
    drop(retry);
    f.finish().await;
}

#[tokio::test]
async fn source_replaced_after_preparation_refuses_commit() {
    let Some(f) = Fixture::new().await else {
        return;
    };
    let spooled = f.prepare(limits()).await.unwrap();
    f.pg.put_source(
        "",
        "text/plain",
        &f.first_path,
        None,
        b"fictional replacement",
    )
    .await
    .unwrap();
    assert!(
        matches!(f.pg.commit_spooled_index(&f.collection, "stale-source", &json!({}), 1, &spooled, &f.fence).await,
        Err(KernelError::Storage(message)) if message.contains("source changed before direct-build commit"))
    );
    f.assert_no_publication().await;
    drop(spooled);
    f.finish().await;
}

struct CancelOnEmptyExtraction(Cancellation);

impl TextExtractor for CancelOnEmptyExtraction {
    fn media_types(&self) -> &[&str] {
        &["application/x-spool-empty"]
    }
    fn extract(&self, _bytes: &[u8]) -> Result<Extracted> {
        self.0.cancel();
        Ok(Extracted::empty(
            ExtractionMethod::Text,
            "fictional empty extraction",
        ))
    }
    fn id(&self) -> &'static str {
        "spool-empty-test@1"
    }
}

#[tokio::test]
async fn cancelled_out_of_order_empty_extraction_stops_while_first_read_is_pending() {
    let Some(f) = Fixture::new().await else {
        return;
    };
    let stop = Cancellation::new();
    let first_waiting = Arc::new(Notify::new());
    let first_path = f.first_path.clone();
    let pg = f
        .with_before_read(move |key| {
            let waiting = first_waiting.clone();
            let is_first = key.path == first_path;
            async move {
                if is_first {
                    waiting.notify_one();
                    std::future::pending::<()>().await;
                } else {
                    waiting.notified().await;
                }
                Ok(())
            }
        })
        .with_extractors(Arc::new(ExtractorRegistry::with_extractors(vec![
            Box::new(CancelOnEmptyExtraction(stop.clone())),
        ])));
    sqlx::query("UPDATE sources SET media_type = 'application/x-spool-empty' WHERE tenant_id = $1")
        .bind(&f.fence.tenant_id)
        .execute(f.pg.pool())
        .await
        .unwrap();
    let mut checkpoints = Vec::new();
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        pg.extract_collection_spooled(
            &f.collection,
            11,
            f.root.clone(),
            limits(),
            &f.fence,
            &stop,
            |done, _| {
                checkpoints.push(done);
                std::future::ready(Ok(()))
            },
        ),
    )
    .await;
    let stopped = matches!(result, Ok(Err(ref e)) if e.to_string() == f.fence.stale().to_string());
    drop(result);
    f.assert_no_publication().await;
    f.finish().await;
    assert!(
        stop.is_cancelled(),
        "the empty extraction must have signalled cancellation"
    );
    assert!(
        stopped,
        "cancellation must stop before waiting for the first source to finish"
    );
    assert!(checkpoints.is_empty());
}

#[derive(Default)]
struct Reports(std::sync::Mutex<Vec<IndexBuildMetrics>>);
impl IndexBuildObserver for Reports {
    fn index_build_finished(&self, report: &IndexBuildMetrics) {
        self.0.lock().unwrap().push(report.clone());
    }
}

#[tokio::test]
async fn mid_spool_cancel_and_disk_quota_publish_nothing() {
    let Some(f) = Fixture::new().await else {
        return;
    };
    let reports = Arc::new(Reports::default());
    let pg = f.pg.clone().with_index_build_observer(reports.clone());
    let mut timer = pg.index_build_timer(IndexBuildKind::DirectSpool);
    let full = pg
        .extract_collection_spooled_measured(
            &f.collection,
            11,
            f.root.clone(),
            DirectSpoolLimits::new(1, 1024 * 1024, 1).unwrap(),
            &f.fence,
            &Cancellation::new(),
            |_, _| async { Ok(()) },
            &mut timer,
        )
        .await;
    timer.finish(&full);
    drop(timer);
    let Err(error) = full else {
        panic!("quota must fail the build")
    };
    assert_eq!(classify(&error).code, Some(JobFailureCode::StorageError));
    assert!(error.to_string().contains("quota exhausted"));
    f.assert_no_publication().await;
    assert!(f.attempts().is_empty());

    let stop = Cancellation::new();
    let mut timer = pg.index_build_timer(IndexBuildKind::DirectSpool);
    let result = pg
        .extract_collection_spooled_measured(
            &f.collection,
            11,
            f.root.clone(),
            DirectSpoolLimits::new(1, 1024 * 1024, 1024 * 1024).unwrap(),
            &f.fence,
            &stop,
            |done, _| {
                let f = &f;
                let stop = &stop;
                async move {
                    if done == 1 {
                        let path = f.attempts().pop().unwrap().join("chunks");
                        assert!(std::fs::metadata(path).unwrap().len() > 0);
                        assert!(
                            BuildJobs::new(f.pg.pool().clone())
                                .cancel(&f.fence.tenant_id, &f.fence.job_id)
                                .await?
                        );
                        stop.cancel();
                    }
                    Ok(())
                }
            },
            &mut timer,
        )
        .await;
    timer.finish(&result);
    drop(timer);
    assert!(matches!(result, Err(e) if e.to_string() == f.fence.stale().to_string()));
    f.assert_no_publication().await;
    f.finish().await;

    let reports = reports.0.lock().unwrap();
    assert_eq!(reports.len(), 2);
    let failed = &reports[0];
    let cancelled = &reports[1];
    assert_eq!(failed.outcome, IndexBuildOutcome::Failed);
    assert_eq!(
        failed.sources,
        SourceOutcomes {
            intended: 2,
            failed: 1,
            not_attempted: 1,
            ..Default::default()
        }
    );
    assert_eq!(cancelled.outcome, IndexBuildOutcome::Cancelled);
    assert_eq!(
        cancelled.sources,
        SourceOutcomes {
            intended: 2,
            uncommitted: 1,
            cancelled: 1,
            ..Default::default()
        }
    );
    for report in reports.iter() {
        assert_eq!(report.committed_chunks, 0);
        assert!(report.source_bytes > 0);
        assert!(report.phases[IndexBuildPhase::Stage as usize] > std::time::Duration::ZERO);
        assert_eq!(
            report
                .phase_durations()
                .map(|(_, elapsed)| elapsed)
                .sum::<std::time::Duration>(),
            report.total
        );
    }
}

#[tokio::test]
async fn parallel_spool_metrics_attribute_checkpoint_and_worker_failures() {
    for panic_in_worker in [false, true] {
        let Some(f) = Fixture::new().await else {
            return;
        };
        let first_path = f.first_path.clone();
        let barrier = Arc::new(tokio::sync::Barrier::new(2));
        let pg = f.with_before_read(move |key| {
            let barrier = barrier.clone();
            let panic_here = panic_in_worker && key.path == first_path;
            async move {
                barrier.wait().await;
                assert!(!panic_here, "injected read worker panic");
                Ok(())
            }
        });
        let reports = Arc::new(Reports::default());
        let pg = pg.with_index_build_observer(reports.clone());
        let mut timer = pg.index_build_timer(IndexBuildKind::DirectSpool);
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(30),
            pg.extract_collection_spooled_measured(
                &f.collection,
                11,
                f.root.clone(),
                limits(),
                &f.fence,
                &Cancellation::new(),
                |_, total| async move {
                    assert_eq!(total, 2);
                    Err(KernelError::Storage("injected checkpoint failure".into()))
                },
                &mut timer,
            ),
        )
        .await
        .unwrap();
        timer.finish(&result);
        drop(timer);

        let Err(error) = result else {
            panic!("the spool must fail")
        };
        let expected = if panic_in_worker {
            "injected read worker panic"
        } else {
            "injected checkpoint failure"
        };
        assert!(error.to_string().contains(expected), "{error}");
        f.assert_no_publication().await;
        f.finish().await;
        let reports = reports.0.lock().unwrap();
        assert_eq!(reports.len(), 1);
        let report = &reports[0];
        assert_eq!(report.outcome, IndexBuildOutcome::Failed);
        assert_eq!(
            report.sources,
            SourceOutcomes {
                intended: 2,
                failed: 2,
                ..Default::default()
            }
        );
        assert_eq!(report.committed_chunks, 0);
    }
}

#[tokio::test]
async fn reclaimed_claim_and_foreign_tenant_cannot_use_an_attempt_spool() {
    let Some(f) = Fixture::new().await else {
        return;
    };
    let spooled = f.prepare(limits()).await.unwrap();
    let foreign = PgRetrieval::new(f.pg.pool().clone(), "foreign-tenant");
    let foreign_fence = JobFence {
        tenant_id: "foreign-tenant".into(),
        ..f.fence.clone()
    };
    // Even an independently current claim with the same job id, node and
    // generation does not get authority to open the other tenant's file.
    sqlx::query(
        "INSERT INTO index_build_jobs
            (tenant_id, job_id, kind, scope_kind, scope_id, state, claimed_by,
             claimed_at, attempts, requested_by)
         SELECT $3, job_id, kind, scope_kind, scope_id, state, claimed_by,
                claimed_at, attempts, requested_by FROM index_build_jobs
          WHERE tenant_id = $1 AND job_id = $2",
    )
    .bind(&f.fence.tenant_id)
    .bind(&f.fence.job_id)
    .bind(&foreign_fence.tenant_id)
    .execute(f.pg.pool())
    .await
    .unwrap();
    assert!(matches!(
        foreign
            .read_spooled_chunks(&spooled, &f.collection, &foreign_fence)
            .await,
        Err(KernelError::InvalidInput(_))
    ));
    assert!(BuildJobs::new(f.pg.pool().clone())
        .cancel(&foreign_fence.tenant_id, &foreign_fence.job_id)
        .await
        .unwrap());

    sqlx::query("UPDATE index_build_jobs SET attempts = 2 WHERE tenant_id = $1 AND job_id = $2")
        .bind(&f.fence.tenant_id)
        .bind(&f.fence.job_id)
        .execute(f.pg.pool())
        .await
        .unwrap();
    assert!(
        matches!(f.pg.commit_spooled_index(&f.collection, "stale", &json!({}), 1, &spooled, &f.fence).await,
                     Err(e) if e.to_string() == f.fence.stale().to_string())
    );
    f.assert_no_publication().await;
    let next = JobFence {
        generation: 2,
        ..f.fence.clone()
    };
    assert!(matches!(
        f.pg.read_spooled_chunks(&spooled, &f.collection, &next)
            .await,
        Err(KernelError::InvalidInput(_))
    ));
    drop(spooled);
    f.finish().await;
}

#[tokio::test]
async fn startup_reclaims_an_orphan_and_retains_the_live_attempt() {
    let Some(f) = Fixture::new().await else {
        return;
    };
    let live = f.prepare(limits()).await.unwrap();
    let live_path = f.attempts().pop().unwrap();
    // Files a crashed builder left after its operating-system lock closed.
    let orphan = f
        .spool_dir()
        .join(uuid::Uuid::new_v4().simple().to_string());
    std::fs::create_dir(&orphan).unwrap();
    std::fs::write(orphan.join("owner.lock"), []).unwrap();
    std::fs::write(orphan.join("quota"), [255; 16]).unwrap();
    std::fs::write(orphan.join("chunks"), b"fictional orphan data").unwrap();
    let neighbor = f.root.join("other-staging");
    std::fs::write(&neighbor, b"keep").unwrap();
    assert_eq!(reclaim_direct_spools(f.root.clone()).await.unwrap(), 1);
    assert_eq!(f.attempts(), vec![live_path]);
    assert_eq!(std::fs::read(&neighbor).unwrap(), b"keep");
    assert_eq!(reclaim_direct_spools(f.root.clone()).await.unwrap(), 0);
    drop(live);
    std::fs::remove_file(neighbor).unwrap();
    f.finish().await;
}

#[tokio::test]
async fn oversized_replacement_and_corrupted_spool_roll_back_shared_writes() {
    use std::io::{Read, Seek, SeekFrom, Write};

    let Some(f) = Fixture::new().await else {
        return;
    };
    let key = SourceKey::new(&f.fence.tenant_id, &f.first_path, "").unwrap();
    let pg_store = f.pg.source_store();
    let original = pg_store.get(&key).await.unwrap();
    let replacement = vec![b'x'; 1024 * 1024];
    // The backing blob can grow before the concurrent upload updates its row.
    pg_store
        .put(&key, "text/plain", &replacement)
        .await
        .unwrap();
    assert!(
        matches!(f.prepare(limits()).await, Err(KernelError::Storage(e)) if e.contains("input limit"))
    );
    f.assert_no_publication().await;
    pg_store.put(&key, "text/plain", &original).await.unwrap();

    let spooled = f.prepare(limits()).await.unwrap();
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(f.attempts().pop().unwrap().join("chunks"))
        .unwrap();
    file.seek(SeekFrom::Start(4)).unwrap();
    let mut digest_byte = [0];
    file.read_exact(&mut digest_byte).unwrap();
    file.seek(SeekFrom::Start(4)).unwrap();
    file.write_all(&[digest_byte[0] ^ 1]).unwrap();
    drop(file);
    assert!(
        matches!(f.pg.commit_spooled_index(&f.collection, "damaged", &json!({}), 1, &spooled, &f.fence).await,
        Err(KernelError::Storage(e)) if e.contains("failed hash verification"))
    );
    f.assert_no_publication().await;
    drop(spooled);
    f.finish().await;
}

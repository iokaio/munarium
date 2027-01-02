// SPDX-License-Identifier: Apache-2.0
use super::*;
use munarium_retrieval_pg::{
    direct::PreparedBuild,
    index_build_metrics::{ExtractionCacheReason, IndexBuildMetrics, IndexBuildObserver},
    Cancellation,
};
use std::sync::Mutex;
use tokio::sync::Barrier;

use ExtractionCacheReason::{BlockedRetention, HashMismatch, Hit, MissAbsent, MissDescriptor};

#[derive(Default)]
struct Events(Mutex<Vec<ExtractionCacheReason>>);

impl IndexBuildObserver for Events {
    fn index_build_finished(&self, _: &IndexBuildMetrics) {}

    fn extraction_cache(&self, reason: ExtractionCacheReason) {
        self.0.lock().unwrap().push(reason);
    }
}

impl Events {
    fn take(&self) -> Vec<ExtractionCacheReason> {
        std::mem::take(&mut *self.0.lock().unwrap())
    }
}

impl Corpus {
    fn reuse(&self) -> (PgRetrieval, Arc<Events>) {
        let events = Arc::new(Events::default());
        let pg = self
            .pg
            .clone()
            .with_extraction_reuse(true)
            .with_index_build_observer(events.clone());
        (pg, events)
    }

    async fn prepare(&self, pg: &PgRetrieval) -> PreparedBuild {
        pg.extract_collection_prepared(&self.collection, JOB_MAX_CHARS)
            .await
            .unwrap()
    }

    async fn count_entries(&self) -> i64 {
        sqlx::query_scalar("SELECT COUNT(*) FROM extraction_cache WHERE tenant_id=$1")
            .bind(&self.tenant)
            .fetch_one(self.pg.pool())
            .await
            .unwrap()
    }

    async fn bind_new(&self, path: &str, media: &str, bytes: &[u8]) -> String {
        let (id, _, _) = self
            .pg
            .put_source("", media, path, Some("para"), bytes)
            .await
            .unwrap();
        self.pg
            .bind_source(&self.collection, &id, None)
            .await
            .unwrap();
        id
    }
}

#[tokio::test]
async fn cold_warm_exact_builds_round_trip_chunks_outcomes_and_locators() {
    let Some(corpus) = Corpus::new("text/csv", "Berth,Status\n12,Ouvert 🛟").await else {
        return;
    };
    corpus
        .bind_new("ledger.md", "text/markdown", "## Harbor\n\nOpen".as_bytes())
        .await;
    let (pg, events) = corpus.reuse();
    let pg = pg.with_exact_spans(64);
    let cold = corpus.prepare(&pg).await;
    assert_eq!(events.take(), [MissAbsent, MissAbsent]);
    let warm = corpus.prepare(&pg).await;
    assert_eq!(events.take(), [Hit, Hit]);
    let uncached = corpus
        .prepare(&corpus.pg.clone().with_exact_spans(64))
        .await;
    let chunks = serde_json::to_value(&cold.chunks).unwrap();
    assert_eq!(chunks, serde_json::to_value(&warm.chunks).unwrap());
    assert_eq!(chunks, serde_json::to_value(&uncached.chunks).unwrap());
    assert!(cold
        .chunks
        .iter()
        .any(|c| c.metadata["location"]["unit"] == "cell"));
    assert!(cold
        .chunks
        .iter()
        .any(|c| c.metadata["location"]["unit"] == "paragraph"));
    for (a, b) in cold.outcomes.iter().zip(&warm.outcomes) {
        assert_eq!(
            (&a.source_id, a.status, &a.method, &a.extracted_text_sha256),
            (&b.source_id, b.status, &b.method, &b.extracted_text_sha256)
        );
    }
    let built = corpus.build(&pg).await;
    assert_eq!(events.take(), [Hit, Hit]);
    let coverage = pg.index_location_coverage(&built.id).await.unwrap();
    assert_eq!(coverage["invalid_sources"], 0);
    assert_eq!(coverage["source_outcomes"], 2);
    assert_eq!(coverage["located_chunks"], cold.chunks.len());
    assert_eq!(corpus.count_entries().await, 2);
}

#[tokio::test]
async fn one_changed_source_and_duplicate_bytes_rebind_in_a_new_ordinary_version() {
    let Some(corpus) = Corpus::new("text/plain", "Fictional harbor roster.").await else {
        return;
    };
    let (pg, events) = corpus.reuse();
    let original = corpus
        .bind_new("schedule", "text/plain", b"Fictional schedule.")
        .await;
    let first = corpus.build(&pg).await;
    assert_eq!(events.take(), [MissAbsent, MissAbsent]);
    assert_eq!(corpus.build(&pg).await.id, first.id);
    assert!(
        events.take().is_empty(),
        "whole-version reuse skips extraction"
    );

    corpus
        .pg
        .put_source(
            "",
            "text/plain",
            PATH,
            Some("para"),
            b"New fictional harbor roster.",
        )
        .await
        .unwrap();
    let duplicate = corpus
        .bind_new("schedule-copy", "text/plain", b"Fictional schedule.")
        .await;
    let second = corpus.build(&pg).await;
    let observed = events.take();
    assert_eq!(observed.len(), 3);
    assert_eq!(observed.iter().filter(|&&reason| reason == Hit).count(), 2);
    assert!(observed.contains(&MissAbsent));
    assert_ne!(first.id, second.id);
    assert_eq!(corpus.count_entries().await, 3);
    let prepared = corpus.prepare(&pg).await;
    for (id, path) in [(original, "schedule"), (duplicate, "schedule-copy")] {
        let chunk = prepared.chunks.iter().find(|c| c.source_id == id).unwrap();
        assert_eq!(chunk.source_path, path);
        assert_eq!(chunk.chunk_id, format!("{id}#0"));
        assert_eq!(chunk.text, "Fictional schedule.");
    }
}

#[tokio::test]
async fn recipe_changes_limits_for_ordinary_semantic_and_shape_builds() {
    let Some(corpus) = Corpus::new("text/plain", "Fictional harbor. ".repeat(36)).await else {
        return;
    };
    let (pg, events) = corpus.reuse();
    let space =
        SemanticSpace::from_descriptor(json!({"model": "fictional"}), SEMANTIC_DIMS).unwrap();
    let original = corpus.build(&pg).await;
    assert_eq!(events.take(), [MissAbsent]);
    let changed = pg
        .build_collection_index(&corpus.collection, RUNBOOK_MAX_CHARS, WATERMARK, false)
        .await
        .unwrap();
    assert_eq!(events.take(), [Hit]);
    let semantic = pg
        .build_semantic_index(&corpus.collection, JOB_MAX_CHARS, WATERMARK, &space)
        .await
        .unwrap();
    let semantic_changed = pg
        .build_semantic_index(&corpus.collection, RUNBOOK_MAX_CHARS, WATERMARK, &space)
        .await
        .unwrap();
    assert_eq!(events.take(), [Hit, Hit]);
    let shape = pg
        .build_index("para", JOB_MAX_CHARS, WATERMARK, false)
        .await
        .unwrap();
    let shape_changed = pg
        .build_index("para", RUNBOOK_MAX_CHARS, WATERMARK, false)
        .await
        .unwrap();
    assert!(events.take().is_empty());
    for (a, b) in [
        (original, changed),
        (semantic, semantic_changed),
        (shape, shape_changed),
    ] {
        assert_ne!(a.id, b.id);
        assert_eq!(a.manifest["recipe"], "reuse@1");
        assert_eq!(a.manifest["max_chars"], JOB_MAX_CHARS);
        assert_eq!(b.manifest["max_chars"], RUNBOOK_MAX_CHARS);
    }
}

#[tokio::test]
async fn extraction_descriptor_settings_each_force_a_miss() {
    let Some(corpus) = Corpus::new("text/plain", "Fictional harbor roster.").await else {
        return;
    };
    let (pg, events) = corpus.reuse();
    let register = |limits, policy| {
        let worker = IsolatedPdfExtractor::from_current_exe(limits).unwrap();
        pg.clone().with_extractors(Arc::new(
            ExtractorRegistry::new()
                .with_isolated_pdf(worker)
                .with_isolated_policy(policy),
        ))
    };
    let limits = IsolatedPdfLimits::DEFAULT_PROFILE;
    let policy = IsolatedPdfPolicy::default();
    let standard = register(limits, policy);
    let first = corpus.build(&standard).await;
    assert_eq!(events.take(), [MissAbsent]);
    for changed in [
        pg.clone(),
        standard.clone().with_exact_spans(JOB_MAX_CHARS),
        register(
            IsolatedPdfLimits {
                memory_bytes: limits.memory_bytes + 1024,
                ..limits
            },
            policy,
        ),
        register(
            IsolatedPdfLimits {
                cpu_seconds: limits.cpu_seconds + 1,
                ..limits
            },
            policy,
        ),
        register(
            IsolatedPdfLimits {
                wall_clock: limits.wall_clock + Duration::from_nanos(1),
                ..limits
            },
            policy,
        ),
        register(
            IsolatedPdfLimits {
                max_output_bytes: limits.max_output_bytes + 1,
                ..limits
            },
            policy,
        ),
        register(
            IsolatedPdfLimits {
                max_concurrent: limits.max_concurrent + 1,
                ..limits
            },
            policy,
        ),
        register(
            IsolatedPdfLimits {
                queue_wait: limits.queue_wait + Duration::from_secs(1),
                ..limits
            },
            policy,
        ),
        register(
            limits,
            IsolatedPdfPolicy {
                escalate_over_budget: true,
                ..policy
            },
        ),
        register(
            limits,
            IsolatedPdfPolicy {
                deferred: DeferredPolicy::Fail,
                ..policy
            },
        ),
        standard.clone().with_doc_intel(Some(Arc::new(OfflineOcr {
            name: "ocr-a",
            text: "Fictional OCR.",
        }))),
        standard.clone().with_doc_intel(Some(Arc::new(OfflineOcr {
            name: "ocr-b",
            text: "Fictional OCR.",
        }))),
    ] {
        assert_ne!(corpus.build(&changed).await.id, first.id);
        assert_eq!(events.take(), [MissDescriptor]);
    }
    corpus.put("text/markdown").await;
    assert_ne!(corpus.build(&standard).await.id, first.id);
    assert_eq!(events.take(), [MissDescriptor]);
}

#[tokio::test]
async fn cache_miss_rejects_corrupt_source_bytes_without_writing_an_entry() {
    let Some(corpus) = Corpus::new("text/plain", "Fictional harbor roster.").await else {
        return;
    };
    let (pg, events) = corpus.reuse();
    sqlx::query("UPDATE source_blobs SET bytes=$3 WHERE tenant_id=$1 AND blob_name=$2")
        .bind(&corpus.tenant)
        .bind(format!("{}/{PATH}", corpus.tenant))
        .bind(b"Fictional changed bytes.".as_slice())
        .execute(pg.pool())
        .await
        .unwrap();
    let result = pg
        .build_collection_index(&corpus.collection, JOB_MAX_CHARS, WATERMARK, false)
        .await;
    assert!(
        matches!(result, Err(KernelError::Storage(message)) if message.contains("differs from the index snapshot"))
    );
    assert_eq!(events.take(), [MissAbsent, HashMismatch]);
    assert_eq!(corpus.count_entries().await, 0);
}

#[tokio::test]
async fn located_inference_from_file_suffix_changes_the_extraction_descriptor() {
    let Some(corpus) = Corpus::new("text/plain", "Fictional harbor roster.").await else {
        return;
    };
    let (pg, events) = corpus.reuse();
    let pg = pg.with_exact_spans(64);
    corpus.prepare(&pg).await;
    assert_eq!(events.take(), [MissAbsent]);
    let new_id = corpus
        .bind_new("notes.md", "text/plain", &corpus.bytes)
        .await;
    let built = corpus.prepare(&pg).await;
    let observed = events.take();
    assert_eq!(observed.len(), 2);
    assert!(observed.contains(&Hit));
    assert!(observed.contains(&MissDescriptor));
    let located = built.chunks.iter().find(|c| c.source_id == new_id).unwrap();
    assert_eq!(located.metadata["location"]["unit"], "paragraph");
}

#[tokio::test]
async fn refused_partial_and_ocr_results_are_uncacheable() {
    let Some(corpus) = Corpus::new("application/pdf", b"%PDF-1.4".as_slice()).await else {
        return;
    };
    let (pg, events) = corpus.reuse();
    for class in [
        FailureClass::ParserFailed,
        FailureClass::Deferred,
        FailureClass::Cancelled,
        FailureClass::OverBudget(Budget::Output),
        FailureClass::IsolationFailed,
    ] {
        let failed = pg
            .clone()
            .with_extractors(Arc::new(ExtractorRegistry::with_extractors(vec![
                Box::new(FailedPdf(class)),
            ])));
        assert!(corpus.prepare(&failed).await.chunks.is_empty());
        assert_eq!(events.take(), [MissAbsent]);
    }
    let ocr = pg.clone().with_doc_intel(Some(Arc::new(OfflineOcr {
        name: "ocr-a",
        text: "Fictional recovered PDF.",
    })));
    assert!(!corpus.prepare(&ocr).await.chunks.is_empty());
    assert_eq!(events.take(), [MissAbsent]);
    assert_eq!(corpus.count_entries().await, 0);
    corpus
        .bind_new("broken.md", "text/markdown", b"Fictional partial\xff")
        .await;
    assert!(!corpus
        .prepare(&pg.with_exact_spans(64))
        .await
        .chunks
        .is_empty());
    assert_eq!(corpus.count_entries().await, 0);
}

struct TextLayerFixture;

impl TextExtractor for TextLayerFixture {
    fn id(&self) -> &'static str {
        "fixture-text-layer@1"
    }

    fn media_types(&self) -> &[&str] {
        &["application/pdf"]
    }

    fn extract(&self, bytes: &[u8]) -> Result<Extracted> {
        let text = "Fictional PDF with a usable text layer.".to_owned();
        let mut pages = vec![munarium_extract::PageSpan {
            number: 1,
            start: 0,
            end: text.len(),
        }];
        if bytes == b"fixture-with-blank-page" {
            pages.push(munarium_extract::PageSpan {
                number: 2,
                start: text.len(),
                end: text.len(),
            });
        }
        Ok(Extracted {
            text,
            method: ExtractionMethod::PdfTextLayer,
            status: munarium_extract::ExtractionStatus::Ok,
            pages,
            layout: munarium_extract::Layout::None,
            note: None,
            failure: None,
        })
    }
}

#[tokio::test]
async fn only_complete_located_pdf_text_layers_are_cached() {
    let Some(corpus) = Corpus::new("application/pdf", b"fixture-complete".as_slice()).await else {
        return;
    };
    let (pg, events) = corpus.reuse();
    let pg = pg.with_extractors(Arc::new(ExtractorRegistry::with_extractors(vec![
        Box::new(TextLayerFixture),
    ])));
    let unlocated = corpus.prepare(&pg).await;
    assert_eq!(unlocated.outcomes[0].method.as_deref(), Some("pdf-text"));
    assert!(!unlocated.chunks.is_empty());
    assert_eq!(events.take(), [MissAbsent]);
    assert_eq!(corpus.count_entries().await, 0);

    let pg = pg.with_exact_spans(64);
    let complete = corpus.prepare(&pg).await;
    assert_eq!(complete.chunks[0].metadata["location"]["unit"], "page");
    assert_eq!(events.take(), [MissAbsent]);
    assert_eq!(corpus.count_entries().await, 1);
    corpus.prepare(&pg).await;
    assert_eq!(events.take(), [Hit]);

    corpus
        .pg
        .put_source(
            "",
            "application/pdf",
            PATH,
            Some("para"),
            b"fixture-with-blank-page",
        )
        .await
        .unwrap();
    let partial = corpus.prepare(&pg).await;
    assert_eq!(partial.outcomes[0].method.as_deref(), Some("pdf-text"));
    assert_eq!(partial.chunks[0].text, complete.chunks[0].text);
    assert_eq!(events.take(), [MissAbsent]);
    assert_eq!(corpus.count_entries().await, 1);
}

#[tokio::test]
async fn oversized_extractions_build_successfully_without_cache_rows() {
    let text_limit = 16 * 1024 * 1024;
    let Some(corpus) = Corpus::new("text/plain", vec![b'x'; text_limit + 1]).await else {
        return;
    };
    let (pg, events) = corpus.reuse();
    let pg = pg.with_cache_defaults(false);
    let built = pg
        .extract_collection_prepared(&corpus.collection, text_limit + 1)
        .await
        .unwrap();
    assert_eq!(built.chunks[0].text.len(), text_limit + 1);
    assert_eq!(events.take(), [MissAbsent]);
    assert_eq!(corpus.count_entries().await, 0);

    let csv = "x\n".repeat(16_000);
    corpus
        .pg
        .put_source("", "text/csv", PATH, Some("para"), csv.as_bytes())
        .await
        .unwrap();
    let pg = pg.with_exact_spans(64);
    let built = corpus.prepare(&pg).await;
    assert_eq!(built.chunks.len(), 16_000);
    assert_eq!(events.take(), [MissAbsent]);
    assert_eq!(corpus.count_entries().await, 0);

    let current = pg.clone().with_cache_defaults(true);
    assert_eq!(
        pg.extraction_profile_sha256(),
        current.extraction_profile_sha256()
    );
    for reason in [MissAbsent, Hit] {
        let admitted = corpus.prepare(&current).await;
        assert_eq!(admitted.chunks.len(), built.chunks.len());
        assert_eq!(events.take(), [reason]);
        assert_eq!(corpus.count_entries().await, 1);
    }
}

#[tokio::test]
async fn cache_write_reservation_tracks_small_and_large_results() {
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
    // Reuse remains useful even when the whole pool is smaller than the
    // maximum size of the encoded coordinates.
    for (length, expected_entries) in [(24usize, 1), (1024 * 1024, 0)] {
        let Some(corpus) = Corpus::new("text/plain", "x".repeat(length)).await else {
            return;
        };
        let charge = Arc::new(AtomicUsize::new(0));
        let (pg, events) = corpus.reuse();
        let pg = pg.with_cache_defaults(true).with_extraction_pool(
            munarium_extract::ExtractionMemory::new(3 * 1024 * 1024, {
                let charge = charge.clone();
                move |size, _| {
                    charge.store(size, SeqCst);
                    if size > 3 * 1024 * 1024 {
                        Err("full".into())
                    } else {
                        Ok(())
                    }
                }
            }),
        );
        let prepared = corpus.prepare(&pg).await;
        assert!(!prepared.chunks.is_empty());
        assert_eq!(events.take(), [MissAbsent]);
        assert_eq!(corpus.count_entries().await, expected_entries);
        let size = charge.load(SeqCst);
        assert!(
            size > length * 5 && size < (length + 1024) * 5,
            "unexpected charge {size}"
        );
        if expected_entries == 1 {
            corpus.prepare(&pg).await;
            assert_eq!(events.take(), [Hit]);
        }
    }
}

#[derive(Clone, Copy)]
enum WhileWaiting {
    Release,
    Cancel,
    Erase,
    EvictLocal,
    EvictPaid,
}

struct CountCalls {
    enabled: bool,
    calls: std::sync::atomic::AtomicUsize,
}

#[async_trait::async_trait]
impl DocumentIntelligence for CountCalls {
    fn id(&self) -> &'static str {
        "offline-reuse"
    }
    fn supports(&self, _: &str) -> bool {
        self.enabled
    }
    async fn analyze(&self, _: &str, _: &[u8]) -> Result<AnalyzedDocument> {
        self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Err(KernelError::InvalidInput("unexpected repeat call".into()))
    }
}

async fn cache_wait_case(action: WhileWaiting) {
    use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
    let Some(corpus) = Corpus::new("text/plain", "Fictional harbor roster.").await else {
        return;
    };
    // A single connection also detects waiting inside a transaction, even
    // when the next operation happens to avoid the same source or row.
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect(&std::env::var("MUNARIUM_TEST_DATABASE_URL").unwrap())
        .await
        .unwrap();
    let provider = Arc::new(CountCalls {
        enabled: matches!(action, WhileWaiting::EvictPaid),
        calls: 0.into(),
    });
    let events = Arc::new(Events::default());
    let pg = PgRetrieval::new(pool.clone(), &corpus.tenant)
        .with_extraction_reuse(true)
        .with_doc_intel(Some(provider.clone()))
        .with_index_build_observer(events.clone());
    let cold = corpus.prepare(&pg).await;
    assert_eq!(events.take(), [MissAbsent]);
    assert_eq!(corpus.count_entries().await, 1);
    let ready = Arc::new(AtomicBool::new(false));
    let attempted = Arc::new(tokio::sync::Notify::new());
    let pg = pg.with_extraction_budget({
        let ready = ready.clone();
        let attempted = attempted.clone();
        move |_| {
            if ready.load(SeqCst) {
                return Ok(());
            }
            attempted.notify_one();
            Err("busy".into())
        }
    });
    let stop = Cancellation::new();
    let warm = pg.extract_collection_prepared_stoppable(
        &corpus.collection,
        JOB_MAX_CHARS,
        |_, _| async { Ok(()) },
        &stop,
    );
    tokio::pin!(warm);
    tokio::select! {
        biased;
        result = &mut warm => panic!("cache read returned before release: {:?}",result.err()),
        _ = attempted.notified() => (),
        _ = tokio::time::sleep(Duration::from_secs(5)) => panic!("never attempted to reserve"),
    }
    let other = async {
        match action {
            WhileWaiting::Cancel => stop.cancel(),
            WhileWaiting::Erase => {
                source_retention::change(&pool, &corpus.tenant, PATH, "deny-and-erase-pg-original")
                    .await
                    .unwrap();
                assert!(
                    source_retention::cleanup_one(&pool, &corpus.tenant, &corpus.source_id)
                        .await
                        .unwrap()
                );
                assert_eq!(corpus.count_entries().await, 0);
            }
            WhileWaiting::EvictLocal | WhileWaiting::EvictPaid => {
                evict(&pool, &corpus.tenant).await
            }
            WhileWaiting::Release => {
                let _connection = pool.acquire().await.unwrap();
            }
        }
    };
    tokio::time::timeout(Duration::from_secs(5), other)
        .await
        .expect("hit kept a lock or connection");
    if !matches!(action, WhileWaiting::Cancel) {
        ready.store(true, SeqCst);
    }
    let result = tokio::time::timeout(Duration::from_secs(5), warm)
        .await
        .expect("cache read stuck");
    match action {
        WhileWaiting::Cancel => assert!(
            matches!(result,Err(KernelError::InvalidInput(message)) if message.contains("cancelled"))
        ),
        WhileWaiting::Erase => assert!(
            matches!(result,Err(KernelError::InvalidInput(message)) if message.starts_with(source_retention::DENIED_PREFIX))
        ),
        // Only an unsupported media type may fall back to local extraction.
        WhileWaiting::EvictPaid => {
            assert!(matches!(result, Err(KernelError::ExtractionDeferred(_))))
        }
        WhileWaiting::Release | WhileWaiting::EvictLocal => {
            let expected = if matches!(action, WhileWaiting::Release) {
                Hit
            } else {
                MissAbsent
            };
            assert_eq!(events.take(), [expected]);
            assert_eq!(
                serde_json::to_value(cold.chunks).unwrap(),
                serde_json::to_value(result.unwrap().chunks).unwrap()
            );
        }
    }
    assert_eq!(provider.calls.load(SeqCst), 0);
}

#[tokio::test]
async fn cache_wait_release() {
    cache_wait_case(WhileWaiting::Release).await;
}

#[tokio::test]
async fn cache_wait_cancel() {
    cache_wait_case(WhileWaiting::Cancel).await;
}

#[tokio::test]
async fn cache_wait_erase() {
    cache_wait_case(WhileWaiting::Erase).await;
}

#[tokio::test]
async fn cache_wait_evict_local() {
    cache_wait_case(WhileWaiting::EvictLocal).await;
}

#[tokio::test]
async fn cache_wait_evict_paid() {
    cache_wait_case(WhileWaiting::EvictPaid).await;
}

async fn evict(pool: &sqlx::PgPool, tenant: &str) {
    sqlx::query("DELETE FROM extraction_cache WHERE tenant_id=$1")
        .bind(tenant)
        .execute(pool)
        .await
        .unwrap();
}

#[tokio::test]
async fn eviction_preserves_original_and_index_version() {
    let Some(corpus) = Corpus::new("text/plain", "Fictional harbor roster.").await else {
        return;
    };
    let (pg, events) = corpus.reuse();
    let first = corpus.build(&pg).await;
    assert_eq!(events.take(), [MissAbsent]);
    let original_chunks = corpus.texts(&first.id).await;
    evict(pg.pool(), &corpus.tenant).await;
    let links: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM extraction_cache_sources WHERE tenant_id=$1")
            .bind(&corpus.tenant)
            .fetch_one(pg.pool())
            .await
            .unwrap();
    assert_eq!(links, 0);
    assert_eq!(corpus.texts(&first.id).await, original_chunks);
    let rebuilt = corpus.prepare(&pg).await;
    assert_eq!(events.take(), [MissAbsent]);
    assert_eq!(rebuilt.chunks[0].text, original_chunks[0]);
}

#[tokio::test]
async fn extraction_cache_collection_guard() {
    let Some(corpus) = Corpus::new("text/plain", "Fictional harbor roster.").await else {
        return;
    };
    let (pg, events) = corpus.reuse();
    corpus.prepare(&pg).await;
    assert_eq!(events.take(), [MissAbsent]);
    let other = pg
        .ensure_collection("another", "para", 0, &[], None)
        .await
        .unwrap();
    pg.bind_source(&other.id, &corpus.source_id, None)
        .await
        .unwrap();
    pg.extract_collection_prepared(&other.id, JOB_MAX_CHARS)
        .await
        .unwrap();
    assert_eq!(events.take(), [MissAbsent]);
    assert_eq!(corpus.count_entries().await, 2);
}

#[tokio::test]
async fn extraction_cache_tenant_guard() {
    let Some(corpus) = Corpus::new("text/plain", "Fictional harbor roster.").await else {
        return;
    };
    let other = Corpus::new("text/plain", corpus.bytes.clone())
        .await
        .unwrap();
    let (pg, events) = corpus.reuse();
    let (other_pg, other_events) = other.reuse();
    corpus.prepare(&pg).await;
    assert_eq!(events.take(), [MissAbsent]);
    // Deliberately collide every key field except tenant to exercise its predicate.
    sqlx::query(
        "INSERT INTO collections (tenant_id,id,name,shape_ref) VALUES ($1,$2,'shared-id','para')",
    )
    .bind(&other.tenant)
    .bind(&corpus.collection)
    .execute(pg.pool())
    .await
    .unwrap();
    other_pg
        .bind_source(&corpus.collection, &other.source_id, None)
        .await
        .unwrap();
    other_pg
        .extract_collection_prepared(&corpus.collection, JOB_MAX_CHARS)
        .await
        .unwrap();
    assert_eq!(other_events.take(), [MissAbsent]);
    assert_eq!(other.count_entries().await, 1);
}

#[tokio::test]
async fn withdrawal_rechecks_retention_after_snapshot_and_erases_all_cached_revisions() {
    let Some(corpus) = Corpus::new("text/plain", "Fictional harbor roster.").await else {
        return;
    };
    let (pg, events) = corpus.reuse();
    let first = corpus.build(&pg).await;
    pg.put_source(
        "",
        "text/plain",
        PATH,
        Some("para"),
        b"Fictional revised roster.",
    )
    .await
    .unwrap();
    corpus.prepare(&pg).await;
    assert_eq!(corpus.count_entries().await, 2);
    assert_eq!(events.take(), [MissAbsent, MissAbsent]);

    let stopped = pg
        .extract_collection_prepared_with(&corpus.collection, JOB_MAX_CHARS, |_, _| async {
            source_retention::change(
                pg.pool(),
                &corpus.tenant,
                PATH,
                "deny-and-erase-pg-original",
            )
            .await
        })
        .await;
    assert!(
        matches!(stopped, Err(KernelError::InvalidInput(message)) if message.starts_with(source_retention::DENIED_PREFIX))
    );
    assert_eq!(events.take(), [BlockedRetention]);
    assert_eq!(
        corpus.count_entries().await,
        2,
        "denial precedes the cleanup transaction"
    );
    assert!(
        source_retention::cleanup_one(pg.pool(), &corpus.tenant, &corpus.source_id)
            .await
            .unwrap()
    );
    assert_eq!(corpus.count_entries().await, 0);
    assert!(pg.index_version_by_id(&first.id).await.is_ok());
}

#[tokio::test]
async fn erasure_of_a_cache_hitting_source_purges_the_shared_entry() {
    let Some(corpus) = Corpus::new("text/plain", "Fictional harbor roster.").await else {
        return;
    };
    let (pg, events) = corpus.reuse();
    corpus.prepare(&pg).await;
    assert_eq!(events.take(), [MissAbsent]);
    let duplicate = corpus
        .bind_new("duplicate", "text/plain", &corpus.bytes)
        .await;
    corpus.prepare(&pg).await;
    assert_eq!(events.take(), [Hit, Hit]);
    assert_eq!(corpus.count_entries().await, 1);
    source_retention::change(
        pg.pool(),
        &corpus.tenant,
        "duplicate",
        "deny-and-erase-pg-original",
    )
    .await
    .unwrap();
    assert!(
        source_retention::cleanup_one(pg.pool(), &corpus.tenant, &duplicate)
            .await
            .unwrap()
    );
    assert_eq!(
        corpus.count_entries().await,
        0,
        "erasing the hitting source must purge the shared entry"
    );
    let original =
        munarium_core::sources::SourceKey::new(&corpus.tenant, PATH, &corpus.content_hash).unwrap();
    assert_eq!(
        pg.source_store().get(&original).await.unwrap(),
        corpus.bytes
    );
}

#[tokio::test]
async fn extraction_cache_scope_guard_rechecks_other_bound_sources() {
    let Some(corpus) = Corpus::new("text/plain", "Fictional harbor roster.").await else {
        return;
    };
    let (pg, events) = corpus.reuse();
    corpus
        .bind_new("second", "text/plain", b"Fictional second roster.")
        .await;
    let cold = corpus.prepare(&pg).await;
    assert_eq!(events.take(), [MissAbsent, MissAbsent]);
    let denied_path = &cold.sources[1].filename;
    let result = pg
        .extract_collection_prepared_with(&corpus.collection, JOB_MAX_CHARS, |done, _| {
            let pg = &pg;
            let tenant = &corpus.tenant;
            async move {
                assert_eq!(done, 0, "scope denial must stop the first hit");
                source_retention::change(pg.pool(), tenant, denied_path, "deny").await
            }
        })
        .await;
    assert!(
        matches!(result, Err(KernelError::InvalidInput(message)) if message.starts_with(source_retention::DENIED_PREFIX))
    );
    assert_eq!(events.take(), [BlockedRetention]);
}

#[tokio::test]
async fn extraction_cache_source_id_guard_survives_unbinding_after_snapshot() {
    let Some(corpus) = Corpus::new("text/plain", "Fictional harbor roster.").await else {
        return;
    };
    let (pg, events) = corpus.reuse();
    corpus.prepare(&pg).await;
    assert_eq!(events.take(), [MissAbsent]);
    let result = pg.extract_collection_prepared_with(&corpus.collection, JOB_MAX_CHARS, |_, _| async {
        sqlx::query("DELETE FROM collection_sources WHERE tenant_id=$1 AND collection_id=$2 AND source_id=$3")
            .bind(&corpus.tenant).bind(&corpus.collection).bind(&corpus.source_id)
            .execute(pg.pool()).await.unwrap();
        source_retention::change(pg.pool(), &corpus.tenant, PATH, "deny").await
    }).await;
    assert!(
        matches!(result, Err(KernelError::InvalidInput(message)) if message.starts_with(source_retention::DENIED_PREFIX))
    );
    assert_eq!(events.take(), [BlockedRetention]);
}

struct GateExtractor(Arc<Barrier>);

impl TextExtractor for GateExtractor {
    fn id(&self) -> &'static str {
        "fixture-gate@1"
    }

    fn media_types(&self) -> &[&str] {
        &["application/x-fixture"]
    }

    fn extract(&self, bytes: &[u8]) -> Result<Extracted> {
        tokio::runtime::Handle::current().block_on(async {
            tokio::time::timeout(Duration::from_secs(10), self.0.wait())
                .await
                .map_err(|_| KernelError::Storage("other fixture extractor never arrived".into()))
        })?;
        Ok(ExtractorRegistry::new().extract("text/plain", bytes))
    }
}

#[tokio::test]
async fn concurrent_population_converges_on_one_complete_entry() {
    let Some(corpus) = Corpus::new("application/x-fixture", "Fictional harbor roster.").await
    else {
        return;
    };
    let (pg, events) = corpus.reuse();
    let pg = pg.with_extractors(Arc::new(ExtractorRegistry::with_extractors(vec![
        Box::new(GateExtractor(Arc::new(Barrier::new(2)))),
    ])));
    let (a, b) = tokio::join!(corpus.prepare(&pg), corpus.prepare(&pg));
    assert_eq!(events.take(), [MissAbsent, MissAbsent]);
    assert_eq!(
        serde_json::to_value(&a.chunks).unwrap(),
        serde_json::to_value(&b.chunks).unwrap()
    );
    assert_eq!(corpus.count_entries().await, 1);
    corpus.prepare(&pg).await;
    assert_eq!(events.take(), [Hit]);
}

struct CancelledExtractor(Cancellation);

impl TextExtractor for CancelledExtractor {
    fn id(&self) -> &'static str {
        "fixture-cancel@1"
    }

    fn media_types(&self) -> &[&str] {
        &["application/x-fixture"]
    }

    fn extract(&self, bytes: &[u8]) -> Result<Extracted> {
        self.0.cancel();
        Ok(ExtractorRegistry::new().extract("text/plain", bytes))
    }
}

#[tokio::test]
async fn cancellation_during_extraction_cannot_populate_cache() {
    let Some(corpus) = Corpus::new("application/x-fixture", "Fictional harbor roster.").await
    else {
        return;
    };
    let (pg, events) = corpus.reuse();
    let stop = Cancellation::new();
    let pg = pg.with_extractors(Arc::new(ExtractorRegistry::with_extractors(vec![
        Box::new(CancelledExtractor(stop.clone())),
    ])));
    let result = pg
        .extract_collection_prepared_stoppable(
            &corpus.collection,
            JOB_MAX_CHARS,
            |_, _| async { Ok(()) },
            &stop,
        )
        .await;
    assert!(
        matches!(result, Err(KernelError::InvalidInput(message)) if message.contains("cancelled"))
    );
    assert_eq!(events.take(), [MissAbsent]);
    assert_eq!(corpus.count_entries().await, 0);
}

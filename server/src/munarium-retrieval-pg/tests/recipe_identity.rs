// SPDX-License-Identifier: Apache-2.0
//! IX-2 characterization of the current PostgreSQL recipe, including gaps.

use std::sync::Arc;
use std::time::Duration;

use munarium_core::docintel::{AnalyzedDocument, DocumentIntelligence};
use munarium_core::retrieval::IndexVersion;
use munarium_core::{KernelError, Result};
use munarium_extract::{
    Budget, DeferredPolicy, Extracted, ExtractionMethod, ExtractorRegistry, FailureClass,
    IsolatedPdfExtractor, IsolatedPdfLimits, IsolatedPdfPolicy, TextExtractor,
};
use munarium_retrieval_pg::semantic::{SemanticSpace, SEMANTIC_DIMS};
use munarium_retrieval_pg::{PgRetrieval, CHUNKER_VERSION, DEFERRED_SOURCES_MEMBER};
use munarium_store_pg::{source_retention, PgStore};
use serde_json::json;

#[path = "recipe_identity/carried.rs"]
mod carried;
#[path = "recipe_identity/reuse.rs"]
mod reuse;

// Effective Server inputs (direct/semantic jobs and a runbook with no shape override).
const JOB_MAX_CHARS: usize = 400;
const RUNBOOK_MAX_CHARS: usize = 2000;
const PATH: &str = "identity/notes";
const WATERMARK: u64 = 7;

struct Corpus {
    pg: PgRetrieval,
    tenant: String,
    collection: String,
    source_id: String,
    content_hash: String,
    bytes: Vec<u8>,
}

impl Corpus {
    async fn new(media_type: &str, bytes: impl Into<Vec<u8>>) -> Option<Self> {
        let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
            eprintln!("SKIPPED: MUNARIUM_TEST_DATABASE_URL is unset");
            return None;
        };
        let tenant = format!("ix2-recipe-{}", uuid::Uuid::new_v4().simple());
        let store = PgStore::connect(&url, &tenant).await.unwrap();
        let pg = PgRetrieval::new(store.pool().clone(), &tenant);
        let collection = pg
            .ensure_collection("recipe-characterization", "para", 0, &[], None)
            .await
            .unwrap()
            .id;
        let bytes = bytes.into();
        let (source_id, content_hash, _) = pg
            .put_source("", media_type, PATH, Some("para"), &bytes)
            .await
            .unwrap();
        pg.bind_source(&collection, &source_id, None).await.unwrap();
        Some(Self {
            pg,
            tenant,
            collection,
            source_id,
            content_hash,
            bytes,
        })
    }

    async fn put(&self, media_type: &str) -> (String, String, bool) {
        self.pg
            .put_source("", media_type, PATH, Some("para"), &self.bytes)
            .await
            .unwrap()
    }

    async fn build(&self, pg: &PgRetrieval) -> IndexVersion {
        pg.build_collection_index(&self.collection, JOB_MAX_CHARS, WATERMARK, false)
            .await
            .unwrap()
    }

    async fn build_semantic(&self, space: &SemanticSpace) -> IndexVersion {
        self.pg
            .build_semantic_index(&self.collection, JOB_MAX_CHARS, WATERMARK, space)
            .await
            .unwrap()
    }

    async fn build_both(&self, pg: &PgRetrieval) -> [IndexVersion; 2] {
        let space =
            SemanticSpace::from_descriptor(json!({"model": "fictional"}), SEMANTIC_DIMS).unwrap();
        [
            self.build(pg).await,
            pg.build_semantic_index(&self.collection, JOB_MAX_CHARS, WATERMARK, &space)
                .await
                .unwrap(),
        ]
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

    fn using(&self, registry: ExtractorRegistry) -> PgRetrieval {
        self.pg.clone().with_extractors(Arc::new(registry))
    }
}

#[tokio::test]
async fn changed_media_type_preserves_old_chunks_and_rebuilds_both_recipes() {
    let Some(corpus) = Corpus::new("text/plain", b"Fictional harbor notes.".as_slice()).await
    else {
        return;
    };
    let first = corpus.build_both(&corpus.pg).await;
    for version in &first {
        assert_eq!(corpus.texts(&version.id).await, ["Fictional harbor notes."]);
    }

    // Same source, path, bytes, shape, settings and watermark. Only MIME dispatch changes.
    let (source_id, content_hash, existed) = corpus.put("application/pdf").await;
    assert_eq!(source_id, corpus.source_id);
    assert_eq!(content_hash, corpus.content_hash);
    assert!(existed);
    let prepared = corpus
        .pg
        .extract_collection_prepared(&corpus.collection, JOB_MAX_CHARS)
        .await
        .unwrap();
    assert_eq!(prepared.sources[0].media_type, "application/pdf");
    assert!(
        prepared.chunks.is_empty(),
        "the new media type yields no text"
    );

    for (original, rebuilt) in first.iter().zip(corpus.build_both(&corpus.pg).await) {
        assert_ne!(rebuilt.id, original.id);
        assert!(corpus
            .pg
            .exported_sources(&corpus.collection, &rebuilt.id)
            .await
            .unwrap()
            .is_empty());
        let err = corpus
            .pg
            .export_collection_chunks(&corpus.collection, &rebuilt.id, |_| {
                panic!("unexpected rebuilt chunk")
            })
            .await
            .unwrap_err();
        assert!(
            matches!(err,KernelError::InvalidInput(message) if message.contains("no committed chunks"))
        );
        assert_eq!(
            corpus.texts(&original.id).await,
            ["Fictional harbor notes."]
        );
    }
}

#[tokio::test]
async fn characterizes_extractor_profile_and_limits_in_the_current_recipe() {
    let Some(corpus) = Corpus::new("text/plain", b"Fictional harbor notes.".as_slice()).await
    else {
        return;
    };
    // The input stays text so the test observes recipe inputs without launching a PDF child.
    let isolated = |limits| {
        corpus.using(
            ExtractorRegistry::new()
                .with_isolated_pdf(IsolatedPdfExtractor::from_current_exe(limits).unwrap()),
        )
    };
    let limits = IsolatedPdfLimits::DEFAULT_PROFILE;
    let legacy = corpus.build_both(&corpus.pg).await;
    let baseline = corpus.build_both(&isolated(limits)).await;
    for (legacy, baseline) in legacy.iter().zip(&baseline) {
        assert_ne!(legacy.id, baseline.id, "isolated extractor profile");
    }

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
        for (built, baseline) in corpus
            .build_both(&isolated(changed))
            .await
            .iter()
            .zip(&baseline)
        {
            assert_ne!(built.id, baseline.id, "changed {setting}");
            assert_ne!(
                built.manifest["extractors"], baseline.manifest["extractors"],
                "changed {setting}"
            );
        }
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
        for (built, baseline) in corpus
            .build_both(&isolated(changed))
            .await
            .iter()
            .zip(&baseline)
        {
            assert_eq!(built.id, baseline.id, "changed {setting}");
        }
    }
}

struct FailedPdf(FailureClass);

impl TextExtractor for FailedPdf {
    fn media_types(&self) -> &[&str] {
        &["application/pdf"]
    }

    fn id(&self) -> &'static str {
        "ix2-test-pdf@1"
    }

    fn extract(&self, _bytes: &[u8]) -> Result<Extracted> {
        Ok(Extracted::failed(
            ExtractionMethod::PdfTextLayer,
            self.0,
            "synthetic PDF failure",
        ))
    }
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

    async fn analyze(&self, _media_type: &str, _bytes: &[u8]) -> Result<AnalyzedDocument> {
        Ok(AnalyzedDocument {
            text: self.text.into(),
            pages_analyzed: 1,
            provider_fingerprint: self.name.into(),
        })
    }
}

#[tokio::test]
async fn characterizes_ocr_escalation_and_provider_omissions_from_the_current_recipe() {
    let Some(corpus) = Corpus::new("application/pdf", b"%PDF-1.4".as_slice()).await else {
        return;
    };
    let (control_source, _, _) = corpus
        .pg
        .put_source(
            "",
            "text/plain",
            "identity/control",
            Some("para"),
            b"Fictional control notes.",
        )
        .await
        .unwrap();
    corpus
        .pg
        .bind_source(&corpus.collection, &control_source, None)
        .await
        .unwrap();
    let pg = |escalate_over_budget| {
        let registry = ExtractorRegistry::with_extractors(vec![Box::new(FailedPdf(
            FailureClass::OverBudget(Budget::Output),
        ))]);
        corpus.using(registry.with_isolated_policy(IsolatedPdfPolicy {
            escalate_over_budget,
            ..Default::default()
        }))
    };
    let primary = Arc::new(OfflineOcr {
        name: "ocr-a",
        text: "Recovered harbor notes.",
    });
    let alternate = Arc::new(OfflineOcr {
        name: "ocr-b",
        text: "Recovered orchard notes.",
    });
    let baseline = pg(false).with_doc_intel(Some(primary.clone()));
    let allowed = pg(true).with_doc_intel(Some(primary));
    let other_provider = pg(true).with_doc_intel(Some(alternate));
    let no_provider = pg(true);
    for (retrieval, expected) in [
        (&baseline, None),
        (&no_provider, None),
        (&allowed, Some("Recovered harbor notes.")),
        (&other_provider, Some("Recovered orchard notes.")),
    ] {
        let prepared = retrieval
            .extract_collection_prepared(&corpus.collection, JOB_MAX_CHARS)
            .await
            .unwrap();
        assert_eq!(
            prepared
                .chunks
                .iter()
                .find(|chunk| chunk.source_id == corpus.source_id)
                .map(|chunk| chunk.text.as_str()),
            expected
        );
    }

    let first = corpus.build_both(&baseline).await;
    let enabled = corpus.build_both(&allowed).await;
    for (original, version) in first.iter().zip(&enabled) {
        assert_eq!(
            original.id, version.id,
            "escalation policy alone shares the current recipe"
        );
        assert_eq!(
            corpus.texts(&version.id).await,
            ["Fictional control notes."]
        );
    }
    for (retrieval, setting) in [
        (&no_provider, "provider presence"),
        (&other_provider, "provider identity"),
    ] {
        for (original, rebuilt) in enabled.iter().zip(corpus.build_both(retrieval).await) {
            assert_eq!(
                original.id, rebuilt.id,
                "changing {setting} shares the current recipe"
            );
        }
    }
}

#[tokio::test]
async fn characterizes_deferred_policy_on_rebuild_of_a_skipped_version() {
    let Some(corpus) = Corpus::new("application/pdf", b"%PDF-1.4".as_slice()).await else {
        return;
    };
    let pg = |deferred| {
        let registry =
            ExtractorRegistry::with_extractors(vec![Box::new(FailedPdf(FailureClass::Deferred))]);
        corpus.using(registry.with_isolated_policy(IsolatedPdfPolicy {
            deferred,
            ..Default::default()
        }))
    };
    let skip = pg(DeferredPolicy::Skip);
    let fail = pg(DeferredPolicy::Fail);
    assert_eq!(skip.extractor_version(), fail.extractor_version());
    let first = corpus.build(&skip).await;
    assert_eq!(
        first.manifest[DEFERRED_SOURCES_MEMBER],
        json!([corpus.source_id])
    );
    let error = fail
        .build_collection_index(&corpus.collection, JOB_MAX_CHARS, WATERMARK, false)
        .await
        .unwrap_err();
    assert!(
        matches!(error, KernelError::ExtractionDeferred(_)),
        "{error:?}"
    );
    assert_ne!(
        corpus.build(&skip).await.id,
        first.id,
        "retry under the same policy also gets a fresh id"
    );
}

#[tokio::test]
async fn characterizes_max_chars_omission_from_current_ordinary_and_semantic_recipes() {
    let text = format!(
        "{}\n\n{}",
        "Fictional harbor notes. ".repeat(12).trim_end(),
        "Fictional orchard notes. ".repeat(12).trim_end()
    );
    let Some(corpus) = Corpus::new("text/plain", text.clone()).await else {
        return;
    };
    let ordinary = |max_chars| {
        corpus
            .pg
            .build_collection_index(&corpus.collection, max_chars, WATERMARK, false)
    };
    let space =
        SemanticSpace::from_descriptor(json!({"model": "fictional"}), SEMANTIC_DIMS).unwrap();
    let semantic = |max_chars| {
        corpus
            .pg
            .build_semantic_index(&corpus.collection, max_chars, WATERMARK, &space)
    };

    let first_ordinary = ordinary(JOB_MAX_CHARS).await.unwrap();
    let first_semantic = semantic(JOB_MAX_CHARS).await.unwrap();
    assert_ne!(
        first_ordinary.id, first_semantic.id,
        "semantic space extends the recipe"
    );
    for (first, later) in [
        (first_ordinary, ordinary(RUNBOOK_MAX_CHARS).await.unwrap()),
        (first_semantic, semantic(RUNBOOK_MAX_CHARS).await.unwrap()),
    ] {
        assert_eq!(first.manifest["chunker"], CHUNKER_VERSION);
        assert_eq!(first.manifest["max_chars"], JOB_MAX_CHARS);
        assert_eq!(
            first.id, later.id,
            "current recipe omits effective max_chars"
        );
        assert_eq!(
            later.manifest["max_chars"], JOB_MAX_CHARS,
            "retains the first build's manifest"
        );
        assert_eq!(
            corpus.texts(&later.id).await,
            text.split("\n\n").collect::<Vec<_>>()
        );
    }

    // A fresh collection lets the 2000 setting reach the chunker on the first build.
    let cold = Corpus::new("text/plain", text.clone()).await.unwrap();
    let ordinary = cold
        .pg
        .build_collection_index(&cold.collection, RUNBOOK_MAX_CHARS, WATERMARK, false)
        .await
        .unwrap();
    let semantic = cold
        .pg
        .build_semantic_index(&cold.collection, RUNBOOK_MAX_CHARS, WATERMARK, &space)
        .await
        .unwrap();
    for first in [ordinary, semantic] {
        assert_eq!(first.manifest["max_chars"], RUNBOOK_MAX_CHARS);
        assert_eq!(cold.texts(&first.id).await, [text.as_str()]);
    }
}

#[tokio::test]
async fn characterizes_semantic_descriptor_fields_in_the_current_recipe() {
    let Some(corpus) = Corpus::new("text/plain", b"Fictional harbor notes.".as_slice()).await
    else {
        return;
    };
    let descriptor = json!({
        "provider_config": "test-config", "endpoint": "test-endpoint", "model": "test-model",
        "dims": SEMANTIC_DIMS, "query_instruction": "", "passage_instruction": "",
        "normalize": "l2", "truncation": "refuse",
    });
    let baseline = SemanticSpace::from_descriptor(descriptor.clone(), SEMANTIC_DIMS).unwrap();
    let first = corpus.build_semantic(&baseline).await;
    for (field, value) in [
        ("provider_config", "other-config"),
        ("endpoint", "other-endpoint"),
        ("model", "other-model"),
        ("query_instruction", "query: "),
        ("passage_instruction", "passage: "),
        ("normalize", "none"),
        ("truncation", "allow"),
    ] {
        // These are descriptor identity tests. The Server's current policy fixes some values.
        let mut changed = descriptor.clone();
        changed[field] = json!(value);
        let space = SemanticSpace::from_descriptor(changed, SEMANTIC_DIMS).unwrap();
        assert_ne!(space.identity, baseline.identity, "changed {field}");
        assert_ne!(
            corpus.build_semantic(&space).await.id,
            first.id,
            "changed {field}"
        );
    }
    let mut other = descriptor;
    other["dims"] = json!(768);
    let space = SemanticSpace::from_descriptor(other, 768).unwrap();
    assert_ne!(space.identity, baseline.identity);
    assert_ne!(corpus.build_semantic(&space).await.id, first.id);
}

#[tokio::test]
async fn current_recipe_reuse_observes_tenant_scope_and_source_denial() {
    // This checks authorization invariants even when a recipe is eligible for reuse.
    let Some(corpus) = Corpus::new("text/plain", b"Fictional harbor notes.".as_slice()).await
    else {
        return;
    };
    let other = Corpus::new("text/plain", corpus.bytes.clone())
        .await
        .unwrap();
    let first = corpus.build(&corpus.pg).await;
    let other_first = other.build(&other.pg).await;
    let foreign = other
        .pg
        .build_collection_index(&corpus.collection, JOB_MAX_CHARS, WATERMARK, false)
        .await;
    assert!(
        matches!(
            foreign,
            Err(KernelError::NotFound {
                kind: "collection",
                ..
            })
        ),
        "{foreign:?}"
    );

    source_retention::change(corpus.pg.pool(), &corpus.tenant, PATH, "deny")
        .await
        .unwrap();
    let denied = corpus
        .pg
        .build_collection_index(&corpus.collection, JOB_MAX_CHARS, WATERMARK, false)
        .await
        .unwrap_err();
    assert!(
        matches!(denied, KernelError::InvalidInput(ref msg) if msg.starts_with(source_retention::DENIED_PREFIX)),
        "{denied:?}"
    );
    assert_ne!(other_first.id, first.id);
    assert_eq!(other.build(&other.pg).await.id, other_first.id);
}

async fn check_semantic_dimensions_route_and_collect_by_index_version() {
    use munarium_core::retrieval::PreparedSearchQuery;
    use munarium_retrieval_pg::semantic::SemanticQuery;

    let corpus = Corpus::new("text/plain", b"Fictional harbor notes.".as_slice())
        .await
        .expect("MUNARIUM_TEST_DATABASE_URL is required");
    let prepared = PreparedSearchQuery {
        lexical: None,
        embedding: None,
        lexical_candidates: 10,
        vector_candidates: 10,
        top_k: 10,
        rrf_k: 60.0,
    };
    let mut versions = Vec::new();
    for dims in [1024, 768, 384] {
        let space =
            SemanticSpace::from_descriptor(json!({"model":"fixture", "dims":dims}), dims).unwrap();
        let index = corpus.build_semantic(&space).await;
        let pending = corpus
            .pg
            .semantic_chunks_pending(&corpus.collection, &index.id, 100)
            .await
            .unwrap();
        assert!(!pending.is_empty());
        let mut vector = vec![0.0; dims];
        vector[0] = 1.0;
        let wrong = vec![
            (pending[0].0.clone(), vector.clone()),
            (pending[0].0.clone(), vec![0.0; dims - 1]),
        ];
        assert!(corpus
            .pg
            .write_semantic_vectors(&corpus.collection, &index.id, &wrong, None)
            .await
            .is_err());
        assert_eq!(
            corpus
                .pg
                .semantic_coverage(&corpus.collection, &index.id)
                .await
                .unwrap()
                .vectors,
            0
        );
        let rows: Vec<_> = pending
            .iter()
            .map(|(id, _)| (id.clone(), vector.clone()))
            .collect();
        corpus
            .pg
            .write_semantic_vectors(&corpus.collection, &index.id, &rows, None)
            .await
            .unwrap();
        assert!(corpus
            .pg
            .semantic_coverage(&corpus.collection, &index.id)
            .await
            .unwrap()
            .complete());
        let query = SemanticQuery {
            vector,
            fingerprint: space.fingerprint(),
        };
        let result = corpus
            .pg
            .search_collection_semantic(&corpus.collection, &prepared, &index.id, &query)
            .await
            .unwrap();
        assert!(!result.hits.is_empty());
        let wrong_query = SemanticQuery {
            vector: vec![1.0; dims - 1],
            fingerprint: space.fingerprint(),
        };
        assert!(corpus
            .pg
            .search_collection_semantic(&corpus.collection, &prepared, &index.id, &wrong_query)
            .await
            .is_err());
        let table = if dims == 1024 {
            "semantic_chunk_vectors"
        } else {
            "semantic_chunk_vectors_any"
        };
        let sql =
            format!("SELECT count(*) FROM {table} WHERE tenant_id = $1 AND index_version_id = $2");
        let count: i64 = sqlx::query_scalar(&sql)
            .bind(&corpus.tenant)
            .bind(&index.id)
            .fetch_one(corpus.pg.pool())
            .await
            .unwrap();
        assert_eq!(count, rows.len() as i64);
        versions.push(index);
    }
    let stranger = PgRetrieval::new(corpus.pg.pool().clone(), "different-tenant");
    for index in &versions {
        assert!(stranger
            .semantic_coverage(&corpus.collection, &index.id)
            .await
            .is_err());
    }
    source_retention::change(corpus.pg.pool(), &corpus.tenant, PATH, "deny")
        .await
        .unwrap();
    for index in &versions {
        let dims = index.manifest["semantic"]["dims"].as_u64().unwrap() as usize;
        let query = SemanticQuery {
            vector: vec![1.0; dims],
            fingerprint: "fixture".into(),
        };
        let error = corpus
            .pg
            .search_collection_semantic(&corpus.collection, &prepared, &index.id, &query)
            .await
            .unwrap_err();
        assert!(
            matches!(error, KernelError::InvalidInput(ref message) if message.starts_with(source_retention::DENIED_PREFIX))
        );
    }
    corpus
        .pg
        .retire_old_collection(&corpus.collection, 0)
        .await
        .unwrap();
    for index in &versions {
        assert_eq!(
            corpus
                .pg
                .semantic_coverage(&corpus.collection, &index.id)
                .await
                .unwrap()
                .vectors,
            0
        );
    }
}

#[tokio::test]
async fn semantic_dimensions_in_workspace_postgres() {
    if std::env::var_os("MUNARIUM_TEST_DATABASE_URL").is_some() {
        check_semantic_dimensions_route_and_collect_by_index_version().await;
    }
}

async fn check_semantic_media_rebuild_after_denial() {
    let corpus = Corpus::new("text/plain", b"Fictional denied harbor notes.".as_slice())
        .await
        .expect("MUNARIUM_TEST_DATABASE_URL is required");
    let other = Corpus::new("text/plain", corpus.bytes.clone())
        .await
        .unwrap();
    let pg = &corpus.pg;
    let collection = pg
        .ensure_collection("media-only", "para", 0, &[], None)
        .await
        .unwrap()
        .id;
    let media = ["text/plain".to_string()];
    let permitted_text = "Fictional permitted meadow notes.";
    pg.put_source(
        "",
        "text/plain",
        "unrelated-prefix/meadow",
        Some("para"),
        permitted_text.as_bytes(),
    )
    .await
    .unwrap();
    pg.bind_matching_sources(&collection, None, &media)
        .await
        .unwrap();
    let spaces = [1024, 768].map(|dims| {
        SemanticSpace::from_descriptor(json!({"model": "fixture", "dims": dims}), dims).unwrap()
    });
    let mut old_versions = Vec::new();
    for space in &spaces {
        let old = pg
            .build_semantic_index(&collection, JOB_MAX_CHARS, WATERMARK, space)
            .await
            .unwrap();
        let pending = pg
            .semantic_chunks_pending(&collection, &old.id, 100)
            .await
            .unwrap();
        assert_eq!(pending.len(), 2);
        old_versions.push(old);
    }
    let other_index = other.build_semantic(&spaces[0]).await;
    source_retention::change(pg.pool(), &corpus.tenant, PATH, "deny")
        .await
        .unwrap();
    assert!(matches!(
        other
            .pg
            .build_semantic_index(&collection, JOB_MAX_CHARS, WATERMARK, &spaces[0])
            .await,
        Err(KernelError::NotFound {
            kind: "collection",
            ..
        })
    ));
    let other_pending = other
        .pg
        .semantic_chunks_pending(&other.collection, &other_index.id, 100)
        .await
        .unwrap();
    assert_eq!(other_pending.len(), 1);

    pg.bind_matching_sources(&collection, None, &media)
        .await
        .unwrap();
    for (space, old) in spaces.iter().zip(old_versions) {
        let pending = pg
            .semantic_chunks_pending(&collection, &old.id, 100)
            .await
            .unwrap();
        assert_eq!(
            pending.len(),
            1,
            "only permitted text may reach the provider"
        );
        assert_eq!(pending[0].1, permitted_text);
        let rebuilt = pg
            .build_semantic_index(&collection, JOB_MAX_CHARS, WATERMARK, space)
            .await
            .unwrap();
        assert_ne!(rebuilt.id, old.id);
        assert_eq!(
            rebuilt.manifest["retention_exclusions"][&corpus.source_id],
            PATH
        );
        let pending = pg
            .semantic_chunks_pending(&collection, &rebuilt.id, 100)
            .await
            .unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].1, permitted_text);
    }
}

#[tokio::test]
async fn semantic_media_rebuild_in_workspace_postgres() {
    if std::env::var_os("MUNARIUM_TEST_DATABASE_URL").is_some() {
        check_semantic_media_rebuild_after_denial().await;
    }
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn semantic_media_rebuild_in_explicit_postgres_tier() {
    check_semantic_media_rebuild_after_denial().await;
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn semantic_dimensions_in_explicit_postgres_tier() {
    check_semantic_dimensions_route_and_collect_by_index_version().await;
}

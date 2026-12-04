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

// Effective Server inputs (direct/semantic jobs and a runbook with no shape override).
const JOB_MAX_CHARS: usize = 400;
const RUNBOOK_MAX_CHARS: usize = 2000;
const PATH: &str = "identity/notes";
const WATERMARK: u64 = 7;

struct Corpus {
    pg: PgRetrieval,
    tenant: String,
    collection: String,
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
        let corpus = Self {
            pg,
            tenant,
            collection,
            bytes: bytes.into(),
        };
        let (source, _, _) = corpus.put(media_type).await;
        corpus
            .pg
            .bind_source(&corpus.collection, &source, None)
            .await
            .unwrap();
        Some(corpus)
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
async fn characterizes_media_type_omission_from_the_current_recipe() {
    let Some(corpus) = Corpus::new("text/plain", b"Fictional harbor notes.".as_slice()).await
    else {
        return;
    };
    let (source, hash, _) = corpus.put("text/plain").await;
    let first = corpus.build(&corpus.pg).await;
    assert_eq!(corpus.texts(&first.id).await, ["Fictional harbor notes."]);

    // Same source, path, bytes, shape, settings and watermark. Only MIME dispatch changes.
    assert_eq!(corpus.put("application/pdf").await, (source, hash, true));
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

    let rebuilt = corpus.build(&corpus.pg).await;
    assert_eq!(rebuilt.id, first.id, "current recipe omits the media type");
    assert_eq!(corpus.texts(&rebuilt.id).await, ["Fictional harbor notes."]);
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
    let legacy = corpus.build(&corpus.pg).await;
    let baseline = corpus.build(&isolated(limits)).await;
    assert_ne!(legacy.id, baseline.id, "isolated extractor profile");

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
        let built = corpus.build(&isolated(changed)).await;
        assert_ne!(built.id, baseline.id, "changed {setting}");
        assert_ne!(
            built.manifest["extractors"], baseline.manifest["extractors"],
            "changed {setting}"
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
        assert_eq!(
            corpus.build(&isolated(changed)).await.id,
            baseline.id,
            "changed {setting}"
        );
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

struct OfflineOcr;

#[async_trait::async_trait]
impl DocumentIntelligence for OfflineOcr {
    fn supports(&self, media_type: &str) -> bool {
        media_type == "application/pdf"
    }

    fn id(&self) -> &'static str {
        "ix2-test-ocr"
    }

    async fn analyze(&self, _media_type: &str, _bytes: &[u8]) -> Result<AnalyzedDocument> {
        Ok(AnalyzedDocument {
            text: "Recovered harbor notes.".into(),
            pages_analyzed: 1,
            provider_fingerprint: "ix2-test-ocr/v1".into(),
        })
    }
}

#[tokio::test]
async fn characterizes_ocr_escalation_and_provider_omissions_from_the_current_recipe() {
    let Some(corpus) = Corpus::new("application/pdf", b"%PDF-1.4".as_slice()).await else {
        return;
    };
    let (trial_source, _, _) = corpus.put("application/pdf").await;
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
    let baseline = pg(false).with_doc_intel(Some(Arc::new(OfflineOcr)));
    let allowed = pg(true).with_doc_intel(Some(Arc::new(OfflineOcr)));
    let no_provider = pg(true);
    for (retrieval, expected) in [
        (&baseline, None),
        (&no_provider, None),
        (&allowed, Some("Recovered harbor notes.")),
    ] {
        let prepared = retrieval
            .extract_collection_prepared(&corpus.collection, JOB_MAX_CHARS)
            .await
            .unwrap();
        assert_eq!(
            prepared
                .chunks
                .iter()
                .find(|chunk| chunk.source_id == trial_source)
                .map(|chunk| chunk.text.as_str()),
            expected
        );
    }

    let first = corpus.build(&baseline).await;
    let enabled = corpus.build(&allowed).await;
    let disconnected = corpus.build(&no_provider).await;
    assert_eq!(
        first.id, enabled.id,
        "escalation policy alone shares the current recipe"
    );
    assert_eq!(
        enabled.id, disconnected.id,
        "provider presence alone shares the current recipe"
    );
    assert_eq!(
        corpus.texts(&enabled.id).await,
        ["Fictional control notes."]
    );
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
    let (source, _, _) = corpus.put("application/pdf").await;
    let first = corpus.build(&skip).await;
    assert_eq!(first.manifest[DEFERRED_SOURCES_MEMBER], json!([source]));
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
    let mut unsupported = descriptor;
    unsupported["dims"] = json!(SEMANTIC_DIMS / 2);
    assert!(matches!(
        SemanticSpace::from_descriptor(unsupported, SEMANTIC_DIMS / 2),
        Err(KernelError::InvalidInput(_))
    ));
}

#[tokio::test]
async fn current_recipe_reuse_observes_tenant_scope_and_source_denial() {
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

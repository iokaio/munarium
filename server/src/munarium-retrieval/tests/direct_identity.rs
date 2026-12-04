// SPDX-License-Identifier: Apache-2.0
//! IX-2 characterization of the direct builder's current `idx2-` spec.

use std::sync::Arc;

use munarium_core::docintel::{AnalyzedDocument, DocumentIntelligence};
use munarium_datastore::model::{BuildSpec, ExtractionStatus, Param};
use munarium_datastore::shard::BUILD_SPEC;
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

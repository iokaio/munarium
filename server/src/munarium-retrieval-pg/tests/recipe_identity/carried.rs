// SPDX-License-Identifier: Apache-2.0
//! What a new index version takes over from an earlier one, so that an upgrade
//! of the extraction profile repeats no call to a paid service.

use super::*;
use munarium_retrieval_pg::semantic::SemanticCoverage;
use munarium_store_pg::carried::{service_text, Scope, ServiceText};
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};

struct PaidService(AtomicUsize);

#[async_trait::async_trait]
impl DocumentIntelligence for PaidService {
    fn supports(&self, media_type: &str) -> bool {
        media_type == "application/pdf"
    }
    fn id(&self) -> &'static str {
        "paid"
    }
    async fn analyze(&self, _: &str, _: &[u8]) -> Result<AnalyzedDocument> {
        let call = self.0.fetch_add(1, SeqCst) + 1;
        Ok(AnalyzedDocument {
            text: format!("Recovered harbor notes.\n\nAnswer number {call}."),
            pages_analyzed: 1,
            provider_fingerprint: "paid/v1".into(),
        })
    }
}

impl Corpus {
    async fn add(&self, path: &str, text: &str) {
        let (id, _, _) = self
            .pg
            .put_source("", "text/plain", path, Some("para"), text.as_bytes())
            .await
            .unwrap();
        self.pg
            .bind_source(&self.collection, &id, None)
            .await
            .unwrap();
    }

    /// The paid text of one version, in chunk order.
    async fn paid_text(&self, version: &IndexVersion) -> String {
        sqlx::query_scalar(
            "SELECT string_agg(text, '' ORDER BY ordinal) FROM collection_chunks
              WHERE tenant_id = $1 AND collection_id = $2 AND index_version_id = $3
                AND source_id = $4",
        )
        .bind(&self.tenant)
        .bind(&self.collection)
        .bind(&version.id)
        .bind(&self.source_id)
        .fetch_one(self.pg.pool())
        .await
        .unwrap()
    }

    /// Make a version look as the previous profile recorded it.
    async fn as_previous_profile(&self, version: &IndexVersion) {
        let changed = sqlx::query(
            "UPDATE index_versions
                SET manifest = jsonb_set(manifest, '{extractors}',
                    to_jsonb(replace(manifest->>'extractors', 'located@5', 'located@4')))
              WHERE tenant_id = $1 AND id = $2
                AND manifest->>'extractors' LIKE '%|located@5|%'",
        )
        .bind(&self.tenant)
        .bind(&version.id)
        .execute(self.pg.pool())
        .await
        .unwrap();
        assert_eq!(changed.rows_affected(), 1);
    }
}

#[tokio::test]
async fn an_upgrade_of_the_profile_keeps_paid_text_without_a_call() {
    let Some(corpus) = Corpus::new("application/pdf", b"%PDF-1.4".as_slice()).await else {
        return;
    };
    let service = Arc::new(PaidService(0.into()));
    let pg = corpus
        .pg
        .clone()
        .with_exact_spans(16)
        .with_doc_intel(Some(service.clone()));
    let first = corpus.build(&pg).await;
    let text = corpus.paid_text(&first).await;
    assert_eq!(text, "Recovered harbor notes.\n\nAnswer number 1.");
    assert_eq!(service.0.load(SeqCst), 1);

    corpus.as_previous_profile(&first).await;
    corpus
        .add("identity/second", "Fictional second notes.")
        .await;
    let second = corpus.build(&pg).await;
    assert_ne!(first.id, second.id);
    assert_eq!(service.0.load(SeqCst), 1, "the upgrade called the service");
    assert_eq!(corpus.paid_text(&second).await, text);

    // Another chunk size is another extraction setting, as before.
    let other = corpus.build(&pg.clone().with_exact_spans(17)).await;
    assert_eq!(service.0.load(SeqCst), 2);
    assert!(corpus.paid_text(&other).await.ends_with("number 2."));

    // Other bytes were never read.
    corpus
        .pg
        .put_source("", "application/pdf", PATH, Some("para"), b"%PDF-1.5")
        .await
        .unwrap();
    let changed = corpus.build(&pg).await;
    assert_eq!(service.0.load(SeqCst), 3);
    assert!(corpus.paid_text(&changed).await.ends_with("number 3."));
}

#[tokio::test]
async fn damaged_or_foreign_paid_text_is_not_kept() {
    let Some(corpus) = Corpus::new("application/pdf", b"%PDF-1.4".as_slice()).await else {
        return;
    };
    let service = Arc::new(PaidService(0.into()));
    let pg = corpus
        .pg
        .clone()
        .with_exact_spans(16)
        .with_doc_intel(Some(service.clone()));
    let first = corpus.build(&pg).await;
    corpus.as_previous_profile(&first).await;

    // The same bytes in another collection belong to another scope.
    let other = corpus
        .pg
        .ensure_collection("another", "para", 0, &[], None)
        .await
        .unwrap()
        .id;
    corpus
        .pg
        .bind_source(&other, &corpus.source_id, None)
        .await
        .unwrap();
    pg.build_collection_index(&other, JOB_MAX_CHARS, WATERMARK, false)
        .await
        .unwrap();
    assert_eq!(service.0.load(SeqCst), 2);

    sqlx::query(
        "DELETE FROM collection_chunks
          WHERE tenant_id = $1 AND collection_id = $2 AND index_version_id = $3 AND ordinal = 0",
    )
    .bind(&corpus.tenant)
    .bind(&corpus.collection)
    .bind(&first.id)
    .execute(corpus.pg.pool())
    .await
    .unwrap();
    corpus
        .add("identity/second", "Fictional second notes.")
        .await;
    corpus.build(&pg).await;
    assert_eq!(service.0.load(SeqCst), 3);
}

#[tokio::test]
async fn paid_text_stays_in_its_shape_and_ends_with_a_withdrawal() {
    let Some(corpus) = Corpus::new("application/pdf", b"%PDF-1.4".as_slice()).await else {
        return;
    };
    let service = Arc::new(PaidService(0.into()));
    let pg = corpus
        .pg
        .clone()
        .with_exact_spans(16)
        .with_doc_intel(Some(service.clone()));
    let build = async || {
        pg.build_index("para", JOB_MAX_CHARS, WATERMARK, false)
            .await
            .unwrap()
    };
    let first = build().await;
    corpus.as_previous_profile(&first).await;
    corpus
        .add("identity/second", "Fictional second notes.")
        .await;
    assert_ne!(build().await.id, first.id);
    assert_eq!(service.0.load(SeqCst), 1, "the upgrade called the service");

    let (extractors, content_hash): (String, String) = sqlx::query_as(
        "SELECT v.manifest->>'extractors', o.source_hash
           FROM index_versions v JOIN index_source_outcomes o
             ON o.tenant_id = v.tenant_id AND o.index_version_id = v.id
          WHERE v.tenant_id = $1 AND v.id = $2 AND o.source_id = $3",
    )
    .bind(&corpus.tenant)
    .bind(&first.id)
    .bind(&corpus.source_id)
    .fetch_one(pg.pool())
    .await
    .unwrap();
    let found = async |scope| {
        let of = ServiceText {
            tenant: &corpus.tenant,
            scope,
            source_id: &corpus.source_id,
            content_hash: &content_hash,
            method: "ocr",
            status: "ok",
            extractors: &extractors,
            profile_sha256: None,
        };
        service_text(pg.pool(), &of).await.unwrap().is_some()
    };
    assert!(found(Scope::Shape("para")).await);
    assert!(!found(Scope::Shape("other")).await);
    assert!(!found(Scope::Collection(&corpus.collection)).await);
    source_retention::change(pg.pool(), &corpus.tenant, PATH, "deny")
        .await
        .unwrap();
    assert!(!found(Scope::Shape("para")).await);
}

#[tokio::test]
async fn vectors_of_another_length_are_not_kept() {
    let Some(corpus) = Corpus::new("text/plain", "Fictional harbor notes.").await else {
        return;
    };
    // The descriptor does not name the dimensions, so the identity is equal.
    let space = |dims| SemanticSpace::from_descriptor(json!({"model": "one"}), dims).unwrap();
    let first = corpus.build_semantic(&space(384)).await;
    let rows: Vec<_> = corpus
        .pg
        .semantic_chunks_pending(&corpus.collection, &first.id, 100)
        .await
        .unwrap()
        .into_iter()
        .map(|(id, _)| (id, vec![1.0; 384]))
        .collect();
    corpus
        .pg
        .write_semantic_vectors(&corpus.collection, &first.id, &rows, None)
        .await
        .unwrap();
    for (path, dims, kept) in [("second", 768, 0), ("third", 384, rows.len() as u64)] {
        corpus
            .add(&format!("identity/{path}"), "Fictional added notes.")
            .await;
        let next = corpus.build_semantic(&space(dims)).await;
        let carried = corpus
            .pg
            .carry_semantic_vectors(&corpus.collection, &next.id, None, None)
            .await
            .unwrap();
        assert_eq!(carried, kept, "{dims}");
    }
}

#[tokio::test]
async fn vectors_of_unchanged_chunks_come_from_the_earlier_version() {
    let Some(corpus) = Corpus::new("text/plain", "Fictional harbor notes.").await else {
        return;
    };
    for dims in [SEMANTIC_DIMS, 384] {
        let space = |model: &str| {
            SemanticSpace::from_descriptor(json!({"model": model, "dims": dims}), dims).unwrap()
        };
        let pending = async |id: &str| {
            corpus
                .pg
                .semantic_chunks_pending(&corpus.collection, id, 100)
                .await
                .unwrap()
        };
        let carry = async |id: &str| {
            corpus
                .pg
                .carry_semantic_vectors(&corpus.collection, id, None, None)
                .await
                .unwrap()
        };
        let first = corpus.build_semantic(&space("one")).await;
        assert_eq!(carry(&first.id).await, 0, "there is no earlier version");
        let rows: Vec<_> = pending(&first.id)
            .await
            .into_iter()
            .enumerate()
            .map(|(index, (id, _))| {
                let mut vector = vec![0.0; dims];
                vector[index] = 1.0;
                (id, vector)
            })
            .collect();
        corpus
            .pg
            .write_semantic_vectors(&corpus.collection, &first.id, &rows, None)
            .await
            .unwrap();

        let added = format!("Fictional notes for {dims}.");
        corpus.add(&format!("identity/{dims}"), &added).await;
        let second = corpus.build_semantic(&space("one")).await;
        assert_eq!(carry(&second.id).await, rows.len() as u64);
        assert_eq!(carry(&second.id).await, 0, "a second try adds nothing");
        let left = pending(&second.id).await;
        assert_eq!(left.len(), 1, "only the new chunk needs the endpoint");
        assert_eq!(left[0].1, added);
        let SemanticCoverage {
            vectors, chunks, ..
        } = corpus
            .pg
            .semantic_coverage(&corpus.collection, &second.id)
            .await
            .unwrap();
        assert_eq!(vectors + 1, chunks);
        let table = if dims == SEMANTIC_DIMS {
            "semantic_chunk_vectors"
        } else {
            "semantic_chunk_vectors_any"
        };
        let same: i64 = sqlx::query_scalar(&format!(
            "SELECT count(*) FROM {table} a JOIN {table} b
                 ON b.tenant_id = a.tenant_id AND b.chunk_id = a.chunk_id
                AND b.embedding::text = a.embedding::text
              WHERE a.tenant_id = $1 AND a.index_version_id = $2 AND b.index_version_id = $3"
        ))
        .bind(&corpus.tenant)
        .bind(&first.id)
        .bind(&second.id)
        .fetch_one(corpus.pg.pool())
        .await
        .unwrap();
        assert_eq!(same, rows.len() as i64);

        // Another model has another space.
        let foreign = corpus.build_semantic(&space("two")).await;
        assert_eq!(carry(&foreign.id).await, 0);
        // Changed text has the same place but needs a new vector.
        corpus
            .add(&format!("identity/{dims}"), "Other fictional words.")
            .await;
        let third = corpus.build_semantic(&space("one")).await;
        carry(&third.id).await;
        let left = pending(&third.id).await;
        assert!(left
            .iter()
            .any(|(_, text)| text == "Other fictional words."));
    }
}

#[tokio::test]
async fn a_withdrawn_source_keeps_no_vector() {
    let Some(corpus) = Corpus::new("text/plain", "Fictional harbor notes.").await else {
        return;
    };
    let space =
        SemanticSpace::from_descriptor(json!({"model": "fictional"}), SEMANTIC_DIMS).unwrap();
    let first = corpus.build_semantic(&space).await;
    let rows: Vec<_> = corpus
        .pg
        .semantic_chunks_pending(&corpus.collection, &first.id, 100)
        .await
        .unwrap()
        .into_iter()
        .map(|(id, _)| (id, vec![1.0; SEMANTIC_DIMS]))
        .collect();
    corpus
        .pg
        .write_semantic_vectors(&corpus.collection, &first.id, &rows, None)
        .await
        .unwrap();
    corpus
        .add("identity/second", "Fictional second notes.")
        .await;
    let second = corpus.build_semantic(&space).await;
    source_retention::change(corpus.pg.pool(), &corpus.tenant, PATH, "deny")
        .await
        .unwrap();
    let carried = corpus
        .pg
        .carry_semantic_vectors(&corpus.collection, &second.id, None, None)
        .await
        .unwrap();
    assert_eq!(carried, 0);
}

/// Local recognition of a scan with one page.
struct ScanFixture;

impl TextExtractor for ScanFixture {
    fn id(&self) -> &'static str {
        "fixture-scan@1"
    }
    fn media_types(&self) -> &[&str] {
        &["application/pdf"]
    }
    fn extract(&self, _: &[u8]) -> Result<Extracted> {
        let text = "Recognized harbor notes.";
        Ok(Extracted {
            text: text.into(),
            status: munarium_extract::ExtractionStatus::Ok,
            method: ExtractionMethod::Ocr,
            pages: vec![munarium_extract::PageSpan {
                number: 1,
                start: 0,
                end: text.len(),
            }],
            layout: munarium_extract::Layout::None,
            note: None,
            failure: None,
        })
    }
}

#[tokio::test]
async fn locally_recognized_text_is_read_again_and_keeps_its_page() {
    let Some(corpus) = Corpus::new("application/pdf", b"%PDF-1.4".as_slice()).await else {
        return;
    };
    let service = Arc::new(PaidService(0.into()));
    let registry = ExtractorRegistry::with_extractors(vec![Box::new(ScanFixture)]);
    let pg = corpus
        .using(registry)
        .with_exact_spans(64)
        .with_doc_intel(Some(service.clone()));
    let first = corpus.build(&pg).await;
    corpus.as_previous_profile(&first).await;
    corpus
        .add("identity/second", "Fictional second notes.")
        .await;
    let second = corpus.build(&pg).await;
    for version in [&first, &second] {
        let page: serde_json::Value = sqlx::query_scalar(
            "SELECT metadata->'location'->'page' FROM chunk_provenance
              WHERE tenant_id = $1 AND index_version_id = $2 AND chunk_id = $3 || '#0'",
        )
        .bind(&corpus.tenant)
        .bind(&version.id)
        .bind(&corpus.source_id)
        .fetch_one(corpus.pg.pool())
        .await
        .unwrap();
        assert_eq!(page["number"], 1);
        assert_eq!(page["region_missing"], "not_measured");
    }
    assert_eq!(service.0.load(SeqCst), 0);
}

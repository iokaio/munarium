// SPDX-License-Identifier: Apache-2.0
//! Pinned legacy output from 32ebb55. See fixtures/legacy-golden.README.md.
use std::sync::Arc;

use munarium_retrieval::direct::build_collection_direct;
use munarium_retrieval::mirror::{LocalStoreFactory, MirrorContext, VectorPolicy};
use munarium_retrieval_pg::{export::ExportedChunk, PgRetrieval};
use munarium_store_pg::{artifacts::ArtifactCatalog, attempts::BuildAttempts, PgStore};
use serde_json::{json, Value};

const TENANT: &str = "ix3-legacy-golden-v1";
const COLLECTION: &str = "col-00000000000000000000000000000031";
const SHAPE: &str = "legacy-golden@1";
const NAME: &str = "legacy-golden";
const LIMIT: usize = 2000;
const WATERMARK: u64 = 7;

fn row(chunk: ExportedChunk) -> Value {
    json!([
        chunk.chunk_id,
        chunk.source_path,
        chunk.source_hash,
        chunk.text,
        chunk.metadata
    ])
}

#[tokio::test]
async fn legacy_collection_shape_and_direct_match_wave_one() {
    let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
        eprintln!("SKIPPED: MUNARIUM_TEST_DATABASE_URL is unset");
        return;
    };
    let store = PgStore::connect(&url, TENANT).await.unwrap();
    let pg = PgRetrieval::new(store.pool().clone(), TENANT);
    sqlx::query(
        "INSERT INTO collections (tenant_id,id,name,shape_ref,access_level,compartments)
         VALUES ($1,$2,$3,$4,0,'{}') ON CONFLICT DO NOTHING",
    )
    .bind(TENANT)
    .bind(COLLECTION)
    .bind(NAME)
    .bind(SHAPE)
    .execute(pg.pool())
    .await
    .unwrap();
    assert_eq!(
        pg.ensure_collection(NAME, SHAPE, 0, &[], None)
            .await
            .unwrap()
            .id,
        COLLECTION
    );
    let fixtures: Value =
        serde_json::from_str(include_str!("fixtures/legacy-inputs.json")).unwrap();
    for source in fixtures.as_array().unwrap() {
        let bytes = hex::decode(source["hex"].as_str().unwrap()).unwrap();
        let (id, _, _) = pg
            .put_source(
                "",
                source["media"].as_str().unwrap(),
                source["path"].as_str().unwrap(),
                Some(SHAPE),
                &bytes,
            )
            .await
            .unwrap();
        pg.bind_source(COLLECTION, &id, None).await.unwrap();
    }

    let shape = pg
        .build_index(SHAPE, LIMIT, WATERMARK, false)
        .await
        .unwrap();
    let collection = pg
        .build_collection_index(COLLECTION, LIMIT, WATERMARK, false)
        .await
        .unwrap();
    let artifacts = tempfile::tempdir().unwrap();
    let stage = tempfile::tempdir().unwrap();
    let context = MirrorContext {
        part_passages: None,
        catalog: ArtifactCatalog::new(store.pool().clone(), TENANT),
        attempts: BuildAttempts::new(store.pool().clone(), TENANT),
        stores: Arc::new(LocalStoreFactory::new(artifacts.path())),
        node_id: "ix3-golden".into(),
        staging_root: stage.path().to_path_buf(),
        artifact_prefix: "v1".into(),
        tenant_path_hash: "golden".into(),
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
    let direct = build_collection_direct(&context, &pg, COLLECTION, LIMIT, WATERMARK)
        .await
        .unwrap();
    let mut chunks = Vec::new();
    pg.export_legacy_chunks(&shape.id, |chunk| {
        chunks.push(row(chunk));
        Ok(())
    })
    .await
    .unwrap();
    let mut observed = json!({ "shape": { "id": shape.id, "chunks": chunks } });
    for (kind, id) in [
        ("collection", collection.id),
        ("direct", direct.index_version_id),
    ] {
        let mut chunks = Vec::new();
        pg.export_collection_chunks(COLLECTION, &id, |chunk| {
            chunks.push(row(chunk));
            Ok(())
        })
        .await
        .unwrap();
        observed[kind] = json!({ "id": id, "chunks": chunks });
    }
    let expected: Value = serde_json::from_str(include_str!("fixtures/legacy-db.json")).unwrap();
    assert_eq!(observed, expected);
}

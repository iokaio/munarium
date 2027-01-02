// SPDX-License-Identifier: Apache-2.0
//! Exercise one immutable version under both rollout choices.
use munarium_datastore::{
    hydrate::{CacheBudget, L1Cache},
    verify::{Limits, ReaderCapabilities},
};
use munarium_retrieval::{
    backfill::backfill_one,
    executor::{ArtifactExecutor, L0Cache},
    inference::DocumentFilter,
    mirror::{LocalStoreFactory, MirrorContext, MirrorTarget, VectorPolicy},
    serving::ServingPlane,
    Retrieval, RetrievalMode,
};
use munarium_retrieval_pg::PgRetrieval;
use munarium_store_pg::{
    artifacts::{ArtifactCatalog, BindingSlot},
    attempts::BuildAttempts,
    rollout::{RolloutChange, RolloutSelector},
    PgStore,
};
use std::sync::Arc;

#[tokio::test]
async fn metadata_filters_preserve_the_same_source_before_both_candidate_limits() {
    filters_agree(false).await;
}

// An artifact of an earlier release has no table of documents.
#[tokio::test]
async fn metadata_filters_work_on_an_artifact_without_a_document_table() {
    filters_agree(true).await;
}

async fn filters_agree(older_artifact: bool) {
    let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
        eprintln!("PostgreSQL URL unset, skipped");
        return;
    };
    let tenant = format!("filters-{}", uuid::Uuid::new_v4().simple());
    let store = PgStore::connect(&url, &tenant).await.unwrap();
    let pool = store.pool();
    let pg = PgRetrieval::new(pool.clone(), &tenant);
    let collection = pg
        .ensure_collection("letters", "article@1", 0, &[], None)
        .await
        .unwrap()
        .id;
    // The document outside each filter ranks first without it.
    for (path, date, body) in [
        ("notes/entry.md", "2026-03-31", "orchid"),
        ("other/entry.md", "2026-04-01", "orchid nebula travel"),
    ] {
        let source = pg
            .put_dated_source(
                "",
                "text/markdown",
                path,
                Some("article@1"),
                Some(date),
                body.as_bytes(),
            )
            .await
            .unwrap()
            .source_id;
        pg.bind_source(&collection, &source, None).await.unwrap();
    }
    let built = pg
        .build_collection_index(&collection, 400, 1, true)
        .await
        .unwrap();
    assert!(built.manifest.get("filter_sources").is_none());
    let pin = built.id;
    let fetched = pg.index_version_by_id(&pin).await.unwrap();
    assert_eq!(fetched.manifest, built.manifest);
    let facts = pg.version_facts(&pin).await.unwrap();
    let sources = pg.exported_sources(&collection, &pin).await.unwrap();
    assert_eq!(sources.len(), 2);
    assert!(!format!("{facts:?}{sources:?}").contains("filter_sources"));
    let artifacts = tempfile::tempdir().unwrap();
    let staging = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    let ctx = MirrorContext {
        part_passages: None,
        catalog: ArtifactCatalog::new(pool.clone(), &tenant),
        attempts: BuildAttempts::new(pool.clone(), &tenant),
        stores: Arc::new(LocalStoreFactory::new(artifacts.path())),
        node_id: "filters".into(),
        staging_root: staging.path().to_owned(),
        artifact_prefix: "v1".into(),
        tenant_path_hash: "t0000".into(),
        faults: None,
        observer: None,
        // The new artifact is a copy with the approximate index, if this
        // build has the engine. The older one is exact.
        vector_policy: VectorPolicy {
            approx_threshold: (!older_artifact).then_some(1),
            ..Default::default()
        },
        job_fence: None,
        job_signal: None,
        publication_damage: None,
    };
    let recorded = |digest: Option<String>| {
        sqlx::query_scalar::<_, Option<String>>(
            "WITH old AS (SELECT filter_sources_sha256 AS digest FROM index_versions WHERE id=$1)
             UPDATE index_versions SET filter_sources_sha256=$2 FROM old WHERE id=$1
             RETURNING old.digest",
        )
        .bind(&pin)
        .bind(digest)
        .fetch_one(pool)
    };
    let digest = match older_artifact {
        true => recorded(None).await.unwrap(),
        false => None,
    };
    backfill_one(
        &ctx,
        &pg,
        MirrorTarget::Collection {
            collection_id: &collection,
        },
        &pin,
    )
    .await
    .unwrap();
    if older_artifact {
        recorded(digest).await.unwrap();
    }
    let kind: String = sqlx::query_scalar(
        "SELECT artifact_plan->'vector'->>'kind' FROM index_artifacts WHERE index_version_id=$1",
    )
    .bind(&pin)
    .fetch_one(pool)
    .await
    .unwrap();
    let approximate = !older_artifact && cfg!(feature = "vector-diskann");
    assert_eq!(kind == "approximate", approximate, "{kind}");
    let staged = ctx
        .catalog
        .binding(&pin, BindingSlot::Staged)
        .await
        .unwrap()
        .unwrap();
    ctx.catalog
        .promote_staged(&pin, staged.generation, 0, "fixture", None)
        .await
        .unwrap();
    let selector = RolloutSelector::new(pool.clone(), &tenant);
    selector
        .create(
            "collection",
            &collection,
            RolloutChange {
                serving: "datastore",
                prewarm_staged: false,
                changed_by: "fixture",
                reason: None,
            },
        )
        .await
        .unwrap();
    let plane = Arc::new(ServingPlane {
        selector,
        executor: Arc::new(ArtifactExecutor {
            catalog: ctx.catalog,
            stores: ctx.stores,
            l0: Arc::new(L0Cache::new(1)),
            cache: Arc::new(
                L1Cache::new(
                    cache.path(),
                    CacheBudget::new(512 * 1024 * 1024, 256 * 1024 * 1024).unwrap(),
                )
                .unwrap(),
            ),
            reader: ReaderCapabilities::v1(),
            limits: Limits::default(),
            isolation_domain: "t0000".into(),
            damage: None,
            holders: None,
        }),
    });
    let filters = [
        DocumentFilter {
            prefixes: vec!["notes/".into()],
            media_types: vec!["text/markdown".into()],
            ..Default::default()
        },
        DocumentFilter {
            dates: Some(munarium_retrieval_pg::DocumentDates {
                from: Some("2026-03-31".into()),
                to: Some("2026-03-31".into()),
            }),
            ..Default::default()
        },
    ];
    for (engine, service) in [
        (
            "postgresql",
            Retrieval::new(pg.clone(), RetrievalMode::Postgres),
        ),
        (
            "datastore",
            Retrieval::new(pg.clone(), RetrievalMode::Datastore).with_serving(plane),
        ),
    ] {
        if engine == "datastore" && !older_artifact {
            // The artifact applies the filter without the list in PostgreSQL.
            sqlx::query("DELETE FROM index_filter_sources WHERE index_version_id=$1")
                .bind(&pin)
                .execute(pool)
                .await
                .unwrap();
        }
        let mut prepared = service.prepare_query("orchid nebula travel", &Default::default());
        prepared.lexical_candidates = 1;
        prepared.vector_candidates = 1;
        prepared.top_k = 1;
        for filter in &filters {
            let (found, execution) = service
                .search_documents(&collection, &prepared, Some(&pin), None, Some(filter))
                .await
                .unwrap();
            assert_eq!(execution.engine, engine);
            assert_eq!(found.hits.len(), 1);
            assert_eq!(found.hits[0].source_path, "notes/entry.md");
            assert_eq!(found.hits[0].lexical_rank, Some(1));
            assert_eq!(found.hits[0].vector_rank, Some(1));
        }
    }
}

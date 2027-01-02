// SPDX-License-Identifier: Apache-2.0
//! A new version keeps the artifact of the active one for what did not change.
use munarium_core::retrieval::SearchHit;
use munarium_datastore::{
    hydrate::{CacheBudget, L1Cache, Residency},
    verify::{Limits, ReaderCapabilities},
};
use munarium_retrieval::{
    backfill::backfill_one,
    executor::{open_index, ArtifactExecutor, ArtifactSource, L0Cache},
    mirror::{
        BuildPhase, LocalStoreFactory, MirrorContext, MirrorOutcome, MirrorTarget, VectorPolicy,
    },
    serving::ServingPlane,
    Retrieval, RetrievalMode,
};
use munarium_retrieval_pg::PgRetrieval;
use munarium_store_pg::{
    artifacts::{ArtifactCatalog, ArtifactRow, BindingSlot},
    attempts::BuildAttempts,
    rollout::{RolloutChange, RolloutSelector},
    source_retention, PgStore,
};
use std::{path::Path, sync::Arc};

struct Fixture {
    pg: PgRetrieval,
    ctx: MirrorContext,
    collection: String,
    service: Retrieval,
}

impl Fixture {
    async fn put(&self, name: &str, body: &str) -> String {
        let path = format!("notes/{name}.md");
        let put = self
            .pg
            .put_source("", "text/markdown", &path, None, body.as_bytes());
        let id = put.await.unwrap().0;
        // Not bound by name, so that a build leaves out a denied document.
        self.pg
            .bind_sources_with_origin(&self.collection, std::slice::from_ref(&id), None, false)
            .await
            .unwrap();
        id
    }

    async fn version(&self) -> String {
        self.pg
            .build_collection_index(&self.collection, 400, 1, false)
            .await
            .unwrap()
            .id
    }

    async fn copy(&self, version: &str) -> MirrorOutcome {
        let target = MirrorTarget::Collection {
            collection_id: &self.collection,
        };
        backfill_one(&self.ctx, &self.pg, target, version)
            .await
            .unwrap()
    }

    /// Serve the staged copy.
    async fn promote(&self, version: &str) -> ArtifactRow {
        let generation = |slot| async move {
            let bound = self.ctx.catalog.binding(version, slot).await.unwrap();
            bound.map_or(0, |b| b.generation)
        };
        let staged = generation(BindingSlot::Staged).await;
        let serving = generation(BindingSlot::Serving).await;
        let bound = self
            .ctx
            .catalog
            .promote_staged(version, staged, serving, "fixture", None)
            .await
            .unwrap();
        let row = self.ctx.catalog.artifact(version, &bound.artifact_id);
        row.await.unwrap().unwrap()
    }

    async fn activate(&self, version: &str) {
        self.pg
            .activate_collection_index(&self.collection, version)
            .await
            .unwrap();
    }

    async fn search(&self, version: &str, words: &str) -> Result<Vec<SearchHit>, String> {
        let mut prepared = self.service.prepare_query(words, &Default::default());
        prepared.top_k = 20;
        let found = self
            .service
            .search_documents(&self.collection, &prepared, Some(version), None, None)
            .await
            .map_err(|e| e.to_string())?;
        assert_eq!(found.1.engine, "datastore");
        Ok(found.0.hits)
    }
}

fn holds(hits: &[SearchHit], word: &str) -> bool {
    hits.iter().any(|h| h.text.contains(word))
}

async fn fixture(url: &str, dir: &Path) -> Fixture {
    let tenant = format!("parts-{}", uuid::Uuid::new_v4().simple());
    let store = PgStore::connect(url, &tenant).await.unwrap();
    let pool = store.pool();
    let pg = PgRetrieval::new(pool.clone(), &tenant);
    let collection = pg
        .ensure_collection("letters", "article@1", 0, &[], None)
        .await
        .unwrap()
        .id;
    let ctx = MirrorContext {
        part_passages: None,
        catalog: ArtifactCatalog::new(pool.clone(), &tenant),
        attempts: BuildAttempts::new(pool.clone(), &tenant),
        stores: Arc::new(LocalStoreFactory::new(dir.join("l2"))),
        node_id: "parts".into(),
        staging_root: dir.join("staging"),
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
    let selector = RolloutSelector::new(pool.clone(), &tenant);
    let change = RolloutChange {
        serving: "datastore",
        prewarm_staged: false,
        changed_by: "fixture",
        reason: None,
    };
    selector
        .create("collection", &collection, change)
        .await
        .unwrap();
    let budget = CacheBudget::new(512 * 1024 * 1024, 256 * 1024 * 1024).unwrap();
    let plane = ServingPlane {
        selector,
        executor: Arc::new(ArtifactExecutor {
            catalog: ctx.catalog.clone(),
            stores: ctx.stores.clone(),
            l0: Arc::new(L0Cache::new(4)),
            cache: Arc::new(L1Cache::new(dir.join("l1"), budget).unwrap()),
            reader: ReaderCapabilities::v1(),
            limits: Limits::default(),
            isolation_domain: "t0000".into(),
            damage: None,
            holders: None,
        }),
    };
    Fixture {
        service: Retrieval::new(pg.clone(), RetrievalMode::Datastore).with_serving(Arc::new(plane)),
        pg,
        ctx,
        collection,
    }
}

#[tokio::test]
async fn a_new_version_keeps_the_unchanged_part() {
    let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
        eprintln!("PostgreSQL URL unset, skipped");
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("staging")).unwrap();
    let mut f = fixture(&url, dir.path()).await;
    let mut ids = Vec::new();
    for i in 0..12 {
        let body = format!("orchid {}number{i}", "nebula travel ".repeat(i % 4));
        ids.push(f.put(&format!("n{i}"), &body).await);
    }
    let first = f.version().await;
    f.copy(&first).await;
    let base = f.promote(&first).await;
    f.activate(&first).await;

    // One document changes, one goes and one is new.
    f.put("n3", "orchid nebula replacement").await;
    sqlx::query("DELETE FROM collection_sources WHERE collection_id=$1 AND source_id=$2")
        .bind(&f.collection)
        .bind(&ids[5])
        .execute(f.pg.pool())
        .await
        .unwrap();
    f.put("added", "orchid travel addition").await;
    let second = f.version().await;
    f.copy(&second).await;
    assert!(!f.promote(&second).await.in_parts);
    let queries = [
        "orchid nebula travel",
        "number7 replacement",
        "number3 number5",
    ];
    let mut whole = Vec::new();
    for words in queries {
        whole.push(f.search(&second, words).await.unwrap());
    }

    // The same version again, now as a small artifact beside the first one.
    f.ctx.part_passages = Some(64);
    let built = f.copy(&second).await;
    let MirrorOutcome::Published { chunks: 2, .. } = &built else {
        panic!("{built:?}");
    };
    let head = f.promote(&second).await;
    assert!(head.in_parts);
    let parts = f.ctx.catalog.parts(&second, &head.artifact_id);
    let parts = parts.await.unwrap();
    assert_eq!(parts.len(), 1);
    assert_eq!(parts[0].artifact_id, base.artifact_id);
    for (words, whole) in queries.into_iter().zip(&whole) {
        let found = f.search(&second, words).await.unwrap();
        assert_eq!(format!("{found:?}"), format!("{whole:?}"), "{words}");
        assert!(!holds(&found, "number3") && !holds(&found, "number5"));
    }
    let again = f.copy(&second).await;
    assert!(
        matches!(&again, MirrorOutcome::AlreadyBuilt { artifact_id } if *artifact_id == head.artifact_id),
        "{again:?}"
    );
    f.activate(&second).await;

    // Open indexes share the part. With too little memory for both, the one
    // that was used last stays open.
    let (stores, isolation) = (f.ctx.stores.as_ref(), "t0000");
    let budget = CacheBudget::new(512 * 1024 * 1024, 256 * 1024 * 1024).unwrap();
    let disk = L1Cache::new(dir.path().join("other"), budget).unwrap();
    let source = |row| ArtifactSource::new(row, stores, isolation).unwrap();
    for (bytes, stay) in [(u64::MAX, 2), (1, 1)] {
        let open = L0Cache::with_memory(usize::MAX, bytes);
        for sources in [vec![source(&base)], vec![source(&head), source(&base)]] {
            let (reader, limits) = (ReaderCapabilities::v1(), Limits::default());
            let found = open_index(
                &disk,
                &open,
                &sources,
                &reader,
                &limits,
                Residency::Opportunistic,
            );
            assert!(found.is_ok());
        }
        assert_eq!(open.len(), stay);
        assert!(open.get(&source(&head).key).is_some());
    }

    // A session bound to the older version still finds what it held.
    let older = f.search(&first, "number3 number5").await.unwrap();
    assert!(holds(&older, "number3") && holds(&older, "number5"));

    // An index with an unusable part gives no partial answer.
    let state = |state: &'static str| {
        sqlx::query("UPDATE index_artifacts SET state=$1 WHERE artifact_id=$2")
            .bind(state)
            .bind(&base.artifact_id)
            .execute(f.pg.pool())
    };
    state("failed").await.unwrap();
    let refused = f.search(&second, "orchid").await.unwrap_err();
    assert!(refused.contains("not verified"), "{refused}");
    state("verified").await.unwrap();

    // A denial takes the document out of every version at once, and the next
    // version keeps no part that holds it.
    let tenant = f.ctx.catalog.tenant_id();
    source_retention::change(f.pg.pool(), tenant, "notes/n7.md", "deny")
        .await
        .unwrap();
    for version in [&first, &second] {
        f.search(version, "number7").await.unwrap_err();
    }
    let third = f.version().await;
    f.copy(&third).await;
    let newest = f.promote(&third).await;
    let parts = f.ctx.catalog.parts(&third, &newest.artifact_id);
    let parts = parts.await.unwrap();
    assert!(parts.iter().all(|p| p.artifact_id != base.artifact_id));
    let found = f.search(&third, "orchid number7").await.unwrap();
    assert_eq!(found.len(), 11);
    assert!(!holds(&found, "number7"));
}

/// Content above the size of a part is sealed in several artifacts, the head
/// last. An interrupted build leaves nothing that answers, and the next one
/// keeps the parts that are ready.
#[tokio::test]
async fn a_large_version_is_sealed_in_several_parts() {
    let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
        eprintln!("PostgreSQL URL unset, skipped");
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("staging")).unwrap();
    let mut f = fixture(&url, dir.path()).await;
    for i in 0..12 {
        let body = format!("orchid {}number{i}", "nebula travel ".repeat(i % 4));
        f.put(&format!("n{i}"), &body).await;
    }
    let version = f.version().await;
    f.copy(&version).await;
    f.promote(&version).await;
    let whole = f.search(&version, "orchid nebula number7").await.unwrap();
    assert_eq!(whole.len(), 12);

    f.ctx.part_passages = Some(5);
    let claims = Arc::new(std::sync::atomic::AtomicU32::new(0));
    f.ctx.faults = Some(Arc::new(move |phase| {
        let second = phase == BuildPhase::AfterClaim
            && claims.fetch_add(1, std::sync::atomic::Ordering::Relaxed) == 1;
        match second {
            true => Err(munarium_core::KernelError::Storage("stopped".into())),
            false => Ok(()),
        }
    }));
    let target = MirrorTarget::Collection {
        collection_id: &f.collection,
    };
    let stopped = backfill_one(&f.ctx, &f.pg, target, &version).await;
    assert!(stopped.unwrap_err().to_string().contains("stopped"));
    let catalog = f.ctx.catalog.clone();
    let staged = || catalog.binding(&version, BindingSlot::Staged);
    assert!(staged().await.unwrap().is_none());
    let sealed = catalog.artifacts_for_version(&version).await.unwrap();
    let [first] = sealed.iter().filter(|a| a.in_parts).collect::<Vec<_>>()[..] else {
        panic!("{sealed:?}");
    };
    let refused = catalog
        .bind_new(
            &version,
            BindingSlot::Staged,
            &first.artifact_id,
            "test",
            None,
        )
        .await
        .unwrap_err();
    assert!(refused.to_string().contains("one part"), "{refused}");

    f.ctx.faults = None;
    let built = f.copy(&version).await;
    let MirrorOutcome::Published { chunks: 2, .. } = &built else {
        panic!("{built:?}");
    };
    let head = f.promote(&version).await;
    let parts = catalog.parts(&version, &head.artifact_id).await.unwrap();
    assert_eq!(parts.len(), 2);
    assert!(parts.iter().any(|p| p.artifact_id == first.artifact_id));
    let found = f.search(&version, "orchid nebula number7").await.unwrap();
    assert_eq!(format!("{found:?}"), format!("{whole:?}"));
    let again = f.copy(&version).await;
    assert!(
        matches!(again, MirrorOutcome::AlreadyBuilt { .. }),
        "{again:?}"
    );
}

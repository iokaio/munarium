// SPDX-License-Identifier: Apache-2.0
//! A new version keeps the artifact of the active one for what did not change.
use munarium_core::retrieval::SearchHit;
use munarium_datastore::{
    hydrate::{CacheBudget, L1Cache, Residency},
    verify::{Limits, ReaderCapabilities},
};
use munarium_retrieval::{
    backfill::backfill_one,
    direct::{DirectBuildOutcome, DirectSpoolLimits},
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
    certified_answers::{self, Passage},
    collections::indexed_documents,
    governance,
    jobs::JobFence,
    original_reads,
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

    /// A queued direct build. From `in_parts` passages on, these are only in
    /// the parts of the index.
    async fn queued(&self, watermark: u64, in_parts: Option<u64>) -> DirectBuildOutcome {
        self.queued_within(watermark, in_parts, None).await.unwrap()
    }

    /// The same with a byte budget of the seal, or `None`.
    async fn queued_within(
        &self,
        watermark: u64,
        in_parts: Option<u64>,
        seal_bytes: Option<u64>,
    ) -> munarium_core::Result<DirectBuildOutcome> {
        let tenant = self.ctx.catalog.tenant_id();
        let job = format!("parts-{}", uuid::Uuid::new_v4().simple());
        sqlx::query(
            "INSERT INTO index_build_jobs
             (tenant_id,job_id,kind,scope_kind,scope_id,state,claimed_by,claimed_at,attempts,requested_by)
             VALUES ($1,$2,'direct','collection',$3,'running',$4,'infinity',1,'test')",
        )
        .bind(tenant)
        .bind(&job)
        .bind(&self.collection)
        .bind(&self.ctx.node_id)
        .execute(self.pg.pool())
        .await
        .unwrap();
        let mut ctx = self.ctx.clone();
        ctx.job_fence = Some(JobFence {
            tenant_id: tenant.into(),
            job_id: job.clone(),
            node_id: ctx.node_id.clone(),
            generation: 1,
        });
        let mut limits = DirectSpoolLimits::new(2, 1024 * 1024, 1024 * 1024).unwrap();
        if let Some(bytes) = seal_bytes {
            limits = limits.with_seal_bytes(bytes).unwrap();
        }
        let built = Retrieval::new(self.pg.clone(), RetrievalMode::Postgres)
            .with_exact_spans(400)
            .with_passages_in_parts_from(in_parts)
            .build_collection_direct_with_limits(
                &ctx,
                &self.collection,
                400,
                watermark,
                Some(limits),
            )
            .await;
        // Only one build of a collection may be open.
        sqlx::query("DELETE FROM index_build_jobs WHERE tenant_id = $1 AND job_id = $2")
            .bind(tenant)
            .bind(&job)
            .execute(self.pg.pool())
            .await
            .unwrap();
        built
    }

    async fn rows(&self, version: &str) -> i64 {
        sqlx::query_scalar(
            "SELECT (SELECT count(*) FROM collection_chunks WHERE index_version_id = $1)
                  + (SELECT count(*) FROM chunk_provenance WHERE index_version_id = $1)",
        )
        .bind(version)
        .fetch_one(self.pg.pool())
        .await
        .unwrap()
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
            ..Default::default()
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

/// A large version leaves no passage in PostgreSQL and answers as before.
#[tokio::test]
async fn a_version_has_its_passages_only_in_parts() {
    let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
        eprintln!("PostgreSQL URL unset, skipped");
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("staging")).unwrap();
    let mut f = fixture(&url, dir.path()).await;
    f.ctx.part_passages = Some(5);
    let mut ids = Vec::new();
    for i in 0..12 {
        let body = format!("orchid {}number{i}", "nebula travel ".repeat(i % 4));
        ids.push(f.put(&format!("n{i}"), &body).await);
    }
    // One document with more than ten passages, whose IDs PostgreSQL does not
    // sort by their number.
    let long: Vec<_> = (0..14)
        .map(|i| format!("lantern{i} {}", "harbor ".repeat(50)))
        .collect();
    f.put("long", &long.join("\n\n")).await;

    // Below the size, the version has rows.
    let rows = f.queued(1, Some(1_000)).await.index_version_id;
    assert!(f.rows(&rows).await > 0 && !f.pg.in_parts(&rows).await.unwrap());
    f.promote(&rows).await;
    f.activate(&rows).await;
    let queries = ["orchid nebula travel", "number7", "lantern11 harbor"];
    let mut before = Vec::new();
    for words in queries {
        before.push(format!("{:?}", f.search(&rows, words).await.unwrap()));
    }

    // The digests from rows and from the prepared passages are equal, so the
    // version keeps the parts of the one before.
    let same = f.queued(2, Some(1)).await.index_version_id;
    assert_ne!(same, rows);
    assert!(f.rows(&same).await == 0 && f.pg.in_parts(&same).await.unwrap());
    let changed = f.pg.changed_documents(&f.collection, &rows, &same).await;
    assert!(changed.unwrap().is_empty());
    let head = f.promote(&same).await;
    let parts = f.ctx.catalog.parts(&same, &head.artifact_id).await.unwrap();
    assert!(parts.iter().any(|p| p.index_version_id == rows));
    f.activate(&same).await;
    for (words, before) in queries.into_iter().zip(&before) {
        let found = f.search(&same, words).await.unwrap();
        assert_eq!(&format!("{found:?}"), before, "{words}");
    }

    f.put("n3", "orchid nebula replacement").await;
    let third = f.queued(3, Some(1)).await.index_version_id;
    f.promote(&third).await;
    f.activate(&third).await;
    let changed = f.pg.changed_documents(&f.collection, &same, &third).await;
    assert_eq!(changed.unwrap(), [ids[3].clone()].into());
    let found = f.search(&third, "number3 replacement").await.unwrap();
    assert!(holds(&found, "replacement") && !holds(&found, "number3"));
    let report = f.pg.verify_collection_index(&third).await.unwrap();
    assert_eq!(report["chunks"], 26, "{report}");
    assert_eq!(report["location_coverage"]["invalid_sources"], 0);
    assert_eq!(report["location_coverage"]["located_chunks"], 26);

    // The same build again finds its parts.
    let again = f.queued(3, Some(1)).await;
    assert!(!again.committed && matches!(again.artifact, MirrorOutcome::AlreadyBuilt { .. }));
    assert!(matches!(
        f.copy(&third).await,
        MirrorOutcome::AlreadyBuilt { .. }
    ));

    // What only PostgreSQL could answer is refused and never empty.
    let tenant = f.ctx.catalog.tenant_id();
    let search =
        f.pg.search_collection(&f.collection, "orchid", Default::default(), None);
    let refused = search.await.unwrap_err().to_string();
    assert!(refused.contains("only in the parts"), "{refused}");
    let selector = RolloutSelector::new(f.pg.pool().clone(), tenant);
    let change = RolloutChange {
        serving: "postgres",
        prewarm_staged: false,
        changed_by: "fixture",
        reason: None,
    };
    let refused = selector.update("collection", &f.collection, change, 1);
    assert!(refused.await.unwrap_err().to_string().contains(&third));
    for (hash, holds) in [(None, true), (Some("other"), false)] {
        let hash = match hash {
            Some(hash) => hash.to_owned(),
            None => {
                let known = f.pg.source_provenance(&ids[4..5]).await.unwrap();
                known[&ids[4]].1.clone()
            }
        };
        let found =
            governance::is_indexed(f.pg.pool(), tenant, &third, &f.collection, &ids[4], &hash);
        assert_eq!(found.await.unwrap(), holds);
    }

    // The way back: the same documents with a new number have rows again, and
    // PostgreSQL may search them.
    let same_number = f.queued(3, None).await;
    assert!(!same_number.committed && same_number.index_version_id == third);
    let back = f.queued(4, None).await.index_version_id;
    assert!(f.rows(&back).await > 0 && !f.pg.in_parts(&back).await.unwrap());
    let changed = f.pg.changed_documents(&f.collection, &third, &back).await;
    assert!(changed.unwrap().is_empty());
    f.promote(&back).await;
    f.activate(&back).await;
    let change = RolloutChange {
        serving: "postgres",
        prewarm_staged: false,
        changed_by: "fixture",
        reason: None,
    };
    let selected = selector.update("collection", &f.collection, change, 1);
    assert_eq!(selected.await.unwrap().unwrap().serving, "postgres");
    let found =
        f.pg.search_collection(&f.collection, "orchid", Default::default(), None);
    assert!(!found.await.unwrap().hits.is_empty());

    // No version reads passages from one without rows, in either order.
    let base = |version, base| {
        sqlx::query("INSERT INTO index_version_bases VALUES ($1, $2, $3)")
            .bind(tenant)
            .bind(version)
            .bind(base)
            .execute(f.pg.pool())
    };
    base(&rows, &third).await.unwrap_err();
    let later = f.version().await;
    base(&later, &rows).await.unwrap();
    let place = sqlx::query("INSERT INTO index_passage_places VALUES ($1, $2)")
        .bind(tenant)
        .bind(&rows)
        .execute(f.pg.pool());
    place.await.unwrap_err();
}

/// A version without rows serves only where its parts can answer, and every
/// kind of build can finish its parts.
#[tokio::test]
async fn a_version_without_rows_is_guarded() {
    let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
        eprintln!("PostgreSQL URL unset, skipped");
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("staging")).unwrap();
    let mut f = fixture(&url, dir.path()).await;
    f.ctx.part_passages = Some(3);
    let mut ids = Vec::new();
    for i in 0..7 {
        let body = format!("orchid number{i} see US443609{i}, not US1234");
        ids.push(f.put(&format!("n{i}"), &body).await);
    }
    f.put("blank", "  ").await;
    let tenant = f.ctx.catalog.tenant_id().to_owned();
    let pool = f.pg.pool().clone();

    // A seal with a byte budget makes one artifact, so the rows stay.
    let bounded = f.queued_within(1, Some(1), Some(64 * 1024 * 1024));
    let rows = bounded.await.unwrap().index_version_id;
    assert!(f.rows(&rows).await > 0 && !f.pg.in_parts(&rows).await.unwrap());
    f.promote(&rows).await;
    f.activate(&rows).await;

    // The build stops after the commit. Its version cannot serve.
    f.put("n3", "orchid replacement see US4436093").await;
    let after_commit = |phase| match phase {
        BuildPhase::AfterLogicalCommit => Err(munarium_core::KernelError::Storage("stop".into())),
        _ => Ok(()),
    };
    f.ctx.faults = Some(Arc::new(after_commit));
    f.queued_within(2, Some(1), None).await.unwrap_err();
    f.ctx.faults = None;
    let version: String = sqlx::query_scalar(
        "SELECT index_version_id FROM index_passage_places WHERE tenant_id = $1",
    )
    .bind(&tenant)
    .fetch_one(&pool)
    .await
    .unwrap();
    let activate = || f.pg.activate_collection_index(&f.collection, &version);
    let refused = activate().await.unwrap_err().to_string();
    assert!(refused.contains("no verified artifact"), "{refused}");
    // These parts cannot be built from PostgreSQL, so that is not advised.
    let anew = munarium_store_pg::index_removals::BUILD_A_NEW_VERSION;
    assert!(refused.contains(anew), "{refused}");

    // A build in memory has the passages too and makes the parts.
    let memory = Retrieval::new(f.pg.clone(), RetrievalMode::Postgres)
        .with_exact_spans(400)
        .build_collection_direct_with_limits(&f.ctx, &f.collection, 400, 2, None)
        .await
        .unwrap();
    assert_eq!(memory.index_version_id, version);
    assert!(!memory.committed && matches!(memory.artifact, MirrorOutcome::Published { .. }));
    let head = f.promote(&version).await;
    assert!(head.in_parts);

    // The selector and the active version cannot pass each other.
    let selector = RolloutSelector::new(pool.clone(), &tenant);
    let to = |serving, generation| {
        let change = RolloutChange {
            serving,
            prewarm_staged: false,
            changed_by: "fixture",
            reason: None,
        };
        selector.update("collection", &f.collection, change, generation)
    };
    to("postgres", 1).await.unwrap().unwrap();
    let refused = activate().await.unwrap_err().to_string();
    assert!(refused.contains("searched in PostgreSQL"), "{refused}");
    to("datastore", 2).await.unwrap().unwrap();
    activate().await.unwrap();
    to("postgres", 3).await.unwrap_err();
    assert!(to("postgres", 2).await.unwrap().is_none());
    let entry = selector.get("collection", &f.collection).await.unwrap();
    assert_eq!(entry.unwrap().serving, "datastore");

    // Numbers are found, and nothing records that there are none.
    let info = f.pg.collection_by_name("letters").await.unwrap();
    let digits = ["4436095".to_owned(), "1234".to_owned()];
    let forms =
        f.pg.number_form_lexemes(std::slice::from_ref(&info), &digits);
    assert_eq!(forms.await.unwrap(), ["us4436095"]);
    f.pg.record_number_lexemes(&info.id, &version)
        .await
        .unwrap();
    f.pg.record_lexeme_frequency(&info.id, &version)
        .await
        .unwrap();
    let words: i64 = sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM index_lexeme_frequency WHERE index_version_id = $1)
              + (SELECT count(*) FROM index_number_lexemes WHERE index_version_id = $1)",
    )
    .bind(&version)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(words, 8, "seven numbers and the mark of the search");
    let refused = f.pg.digest_rows(&f.collection, &version).await.unwrap_err();
    assert!(refused.to_string().contains("only in the parts"));

    // A document without passages is not counted, and no other collection
    // sees this version.
    for (collection, expected) in [(f.collection.as_str(), 7), ("other", 0)] {
        let documents = indexed_documents(&pool, &tenant, collection, &version).await;
        assert_eq!(documents.unwrap(), expected);
        let sources = f.pg.exported_sources(collection, &version).await.unwrap();
        assert_eq!(sources.len() as i64, expected);
    }
    let known = f.pg.source_provenance(&ids[5..6]).await.unwrap();
    for (source_hash, expected) in [(known[&ids[5]].1.as_str(), true), ("other", false)] {
        let cited = original_reads::Cited {
            index_version: &version,
            source_id: &ids[5],
            source_hash,
        };
        let found = original_reads::is_indexed(&pool, &tenant, &f.collection, cited);
        assert_eq!(found.await.unwrap(), expected);
    }

    // A certificate holds for a passage of the version as long as the same
    // undamaged artifact serves it.
    let mut db = pool.acquire().await.unwrap();
    let pin = |number: u32, source_hash: &str| Passage {
        collection_id: f.collection.clone(),
        index_version: version.clone(),
        source_id: ids[5].clone(),
        source_path: "notes/n5.md".into(),
        source_hash: source_hash.into(),
        chunk_id: format!("{}#{number}", ids[5]),
        body: "orchid".into(),
    };
    let hash = known[&ids[5]].1.as_str();
    let wanted = [
        pin(0, hash).chunk_id,
        pin(1, hash).chunk_id,
        "other#0".into(),
    ];
    let found =
        certified_answers::passages(&mut *db, &tenant, &f.collection, &version, &wanted).await;
    let found = found.unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(
        (&found[0].chunk_id, &*found[0].source_hash),
        (&wanted[0], hash)
    );
    let mut padded = pin(0, hash);
    padded.chunk_id.push('0');
    for wrong in [pin(1, hash), pin(0, "other"), padded] {
        let stamps = certified_answers::lock_passages(&mut db, &tenant, &[wrong]).await;
        assert!(stamps.unwrap().is_empty());
    }
    let pins = [pin(0, hash)];
    let before = certified_answers::lock_passages(&mut db, &tenant, &pins).await;
    let before = before.unwrap();
    assert_eq!(before.len(), 1);
    let part = f
        .ctx
        .catalog
        .parts(&version, &head.artifact_id)
        .await
        .unwrap();
    let part = &part[0];
    sqlx::query(
        "INSERT INTO artifact_integrity_pins
             (tenant_id, index_version_id, artifact_id, state, active_incident_id)
         VALUES ($1, $2, $3, 'blocked', 'incident')",
    )
    .bind(&tenant)
    .bind(&part.index_version_id)
    .bind(&part.artifact_id)
    .execute(&pool)
    .await
    .unwrap();
    let damaged = certified_answers::lock_passages(&mut db, &tenant, &pins).await;
    assert!(damaged.unwrap().is_empty());
    let set_state = |state: &'static str| {
        sqlx::query(
            "UPDATE index_artifacts SET state = $4
              WHERE tenant_id = $1 AND index_version_id = $2 AND artifact_id = $3",
        )
        .bind(&tenant)
        .bind(&part.index_version_id)
        .bind(&part.artifact_id)
        .bind(state)
        .execute(&pool)
    };
    for (sql, same) in [
        (
            "UPDATE artifact_integrity_pins SET state = 'cleared', active_incident_id = NULL
              WHERE tenant_id = $1 AND $2 <> ''",
            true,
        ),
        (
            "UPDATE index_artifact_bindings SET generation = generation + 1
              WHERE tenant_id = $1 AND index_version_id = $2 AND slot = 'serving'",
            false,
        ),
    ] {
        let change = sqlx::query(sql).bind(&tenant).bind(&version);
        change.execute(&pool).await.unwrap();
        let after = certified_answers::lock_passages(&mut db, &tenant, &pins).await;
        let after = after.unwrap();
        assert!(after.len() == 1 && (after == before) == same);
    }
    set_state("failed").await.unwrap();
    let unusable = certified_answers::lock_passages(&mut db, &tenant, &pins).await;
    assert!(unusable.unwrap().is_empty());
    set_state("verified").await.unwrap();

    // A passage that also has a row counts once, so it cannot stand for another.
    let mut double = pin(0, hash);
    double.body = sqlx::query_scalar(
        "INSERT INTO collection_chunks (tenant_id, collection_id, index_version_id, chunk_id,
                                        source_id, source_hash, ordinal, text, embedding)
         SELECT tenant_id, collection_id, $2, chunk_id, source_id, source_hash, ordinal, text,
                embedding
           FROM collection_chunks WHERE tenant_id = $1 AND index_version_id = $3 AND chunk_id = $4
         RETURNING text",
    )
    .bind(&tenant)
    .bind(&version)
    .bind(&rows)
    .bind(&double.chunk_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    let found =
        certified_answers::passages(&mut *db, &tenant, &f.collection, &version, &wanted).await;
    assert_eq!(found.unwrap().len(), 1);
    let pair = [double, pin(1, hash)];
    let stamps = certified_answers::lock_passages(&mut db, &tenant, &pair).await;
    assert_eq!(stamps.unwrap().len(), 1);
    sqlx::query("DELETE FROM collection_chunks WHERE tenant_id = $1 AND index_version_id = $2")
        .bind(&tenant)
        .bind(&version)
        .execute(&pool)
        .await
        .unwrap();

    // A version of an old release recorded no documents. All its documents
    // count as changed, also one that the new version does not hold.
    let run = |sql: &'static str, a: String, b: String| {
        sqlx::query(sql)
            .bind(&tenant)
            .bind(a)
            .bind(b)
            .execute(&pool)
    };
    let changed = f.pg.changed_documents(&f.collection, &rows, &version).await;
    assert_eq!(changed.unwrap(), [ids[3].clone()].into());
    run(
        "DELETE FROM index_filter_sources WHERE tenant_id = $1 AND index_version_id = $2
            AND source_id <> $3",
        rows.clone(),
        String::new(),
    )
    .await
    .unwrap();
    run(
        "UPDATE collection_chunks SET source_id = 'gone'
          WHERE tenant_id = $1 AND index_version_id = $2 AND source_id = $3",
        rows.clone(),
        ids[0].clone(),
    )
    .await
    .unwrap();
    let changed = f.pg.changed_documents(&f.collection, &rows, &version).await;
    let changed = changed.unwrap();
    assert!(changed.contains("gone") && ids.iter().all(|id| changed.contains(id)));

    // The rules of the tables hold for changes too.
    let later = f.version().await;
    run(
        "INSERT INTO index_version_bases VALUES ($1, $2, $3)",
        later.clone(),
        rows.clone(),
    )
    .await
    .unwrap();
    for sql in [
        "UPDATE index_version_bases SET base_index_version_id = $3
          WHERE tenant_id = $1 AND index_version_id = $2",
        "UPDATE index_passage_places SET index_version_id = $2
          WHERE tenant_id = $1 AND index_version_id = $3",
        "UPDATE index_filter_sources SET passages = -1
          WHERE tenant_id = $1 AND $2 <> '' AND index_version_id = $3",
        "UPDATE index_filter_sources SET passages_sha256 = NULL
          WHERE tenant_id = $1 AND $2 <> '' AND index_version_id = $3",
    ] {
        run(sql, later.clone(), version.clone()).await.unwrap_err();
    }
}

/// A version whose artifact was retired can be built again. The plan is then
/// another one, so the artifact has an id of its own, also if it holds nothing
/// and would otherwise be the same file for file.
#[tokio::test]
async fn a_retired_version_is_built_again_as_another_artifact() {
    let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
        eprintln!("PostgreSQL URL unset, skipped");
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("staging")).unwrap();
    let f = fixture(&url, dir.path()).await;
    let tenant = f.ctx.catalog.tenant_id();
    f.put("n1", "orchid nebula").await;
    let version = f.version().await;
    let (mut ids, mut plans) = (Vec::new(), Vec::new());
    for _ in 0..3 {
        let built = f.copy(&version).await;
        assert!(
            matches!(built, MirrorOutcome::Published { .. }),
            "{built:?}"
        );
        let row = f.promote(&version).await;
        assert_eq!(f.search(&version, "orchid").await.unwrap().len(), 1);
        ids.push(row.artifact_id);
        plans.push(row.artifact_plan_sha256);
        for statement in [
            "UPDATE index_versions SET built_at = now() - interval '9 days' WHERE tenant_id = $1",
            "UPDATE index_artifacts SET created_at = now() - interval '9 days',
                    verified_at = now() - interval '9 days' WHERE tenant_id = $1",
            "UPDATE index_artifact_binding_events SET occurred_at = now() - interval '9 days'
              WHERE tenant_id = $1",
        ] {
            let old = sqlx::query(statement).bind(tenant);
            old.execute(f.pg.pool()).await.unwrap();
        }
        let hour = std::time::Duration::from_secs(3600);
        let retired =
            munarium_store_pg::index_removals::retire(f.pg.pool(), tenant, &version, hour);
        assert_eq!(retired.await.unwrap(), 1);
        f.search(&version, "orchid").await.unwrap_err();
    }
    for mut different in [ids, plans] {
        different.sort_unstable();
        different.dedup();
        assert_eq!(different.len(), 3);
    }
}

/// A refusal advises to build an artifact again only if PostgreSQL has the
/// passages for it. Otherwise it asks for a new version, and giving up said so.
#[tokio::test]
async fn a_given_up_version_without_passages_is_not_built_again() {
    let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
        eprintln!("UNAVAILABLE: requires MUNARIUM_TEST_DATABASE_URL");
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("staging")).unwrap();
    let mut f = fixture(&url, dir.path()).await;
    f.ctx.part_passages = Some(5);
    let tenant = f.ctx.catalog.tenant_id().to_owned();
    for i in 0..8 {
        f.put(&format!("n{i}"), &format!("orchid number{i}")).await;
    }
    let in_parts = f.queued(1, Some(1)).await.index_version_id;
    f.put("more", "orchid nebula").await;
    let in_rows = f.queued(2, Some(1_000)).await.index_version_id;
    assert!(f.pg.in_parts(&in_parts).await.unwrap() && f.rows(&in_rows).await > 0);
    let pool = f.pg.pool();
    for version in [&in_parts, &in_rows] {
        f.promote(version).await;
    }
    for statement in [
        "UPDATE index_versions SET built_at = now() - interval '9 days' WHERE tenant_id = $1",
        "UPDATE index_artifacts SET created_at = now() - interval '9 days',
                verified_at = now() - interval '9 days' WHERE tenant_id = $1",
        "UPDATE index_artifact_binding_events SET occurred_at = now() - interval '9 days'
          WHERE tenant_id = $1",
    ] {
        sqlx::query(statement)
            .bind(&tenant)
            .execute(pool)
            .await
            .unwrap();
    }
    let hour = std::time::Duration::from_secs(3600);
    for (version, says) in [(&in_parts, true), (&in_rows, false)] {
        let retired = munarium_store_pg::index_removals::retire(pool, &tenant, version, hour);
        assert!(retired.await.unwrap() > 0);
        let reason: String = sqlx::query_scalar(
            "SELECT reason FROM index_artifact_binding_events
              WHERE tenant_id = $1 AND index_version_id = $2 AND operation = 'retire'",
        )
        .bind(&tenant)
        .bind(version)
        .fetch_one(pool)
        .await
        .unwrap();
        assert_eq!(reason.contains("not in PostgreSQL"), says, "{reason}");
    }

    let refusal = |version: String| {
        let (pg, collection) = (f.pg.clone(), f.collection.clone());
        async move {
            let activated = pg.activate_collection_index(&collection, &version).await;
            activated.unwrap_err().to_string()
        }
    };
    let again = "build its artifact again";
    let anew = munarium_store_pg::index_removals::BUILD_A_NEW_VERSION;
    let rebuild = "build the artifact of this version again";
    let told = refusal(in_parts.clone()).await;
    assert!(told.contains(anew) && !told.contains(again), "{told}");
    let told = f.search(&in_parts, "orchid").await.unwrap_err();
    assert!(told.contains(anew) && !told.contains(rebuild), "{told}");
    let told = refusal(in_rows.clone()).await;
    assert!(told.contains(again), "{told}");
    let told = f.search(&in_rows, "orchid").await.unwrap_err();
    assert!(told.contains(rebuild), "{told}");
    // `retireOld` takes the passages of old versions, and then the same holds.
    // Server asks for the serving binding before it comes to the refusal above.
    let served = async |version: &str| {
        let activated = f.service.activate_collection_index(&f.collection, version);
        activated.await.unwrap_err().to_string()
    };
    let bind = "build and promote its artifact";
    let told = served(&in_parts).await;
    assert!(told.contains(anew) && !told.contains(bind), "{told}");
    let told = served(&in_rows).await;
    assert!(told.contains(bind), "{told}");
    // Only `in_rows` has passages in PostgreSQL, one for each document.
    let removed = f.pg.retire_old_collection(&f.collection, 0).await.unwrap();
    assert_eq!(removed, 9);
    let told = served(&in_rows).await;
    assert!(told.contains(anew) && !told.contains(bind), "{told}");
    let told = refusal(in_rows.clone()).await;
    assert!(told.contains(anew) && !told.contains(again), "{told}");
    let told = f.search(&in_rows, "orchid").await.unwrap_err();
    assert!(told.contains(anew) && !told.contains(rebuild), "{told}");
}

/// A PDF of one page with two lines, whose font gives the size of each letter.
fn two_lines(first: &str, second: &str) -> Vec<u8> {
    let content = format!("BT /F1 12 Tf 72 720 Td ({first}) Tj 0 -16 Td ({second}) Tj ET");
    let objects = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [4 0 R] /Count 1 >>".into(),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".into(),
        "<< /Type /Page /Parent 2 0 R /Contents 5 0 R /MediaBox [0 0 612 792] \
         /Resources << /Font << /F1 3 0 R >> >> >>"
            .into(),
        format!(
            "<< /Length {} >>\nstream\n{content}\nendstream",
            content.len()
        ),
    ];
    let mut out = String::from("%PDF-1.4\n");
    let mut offsets = Vec::new();
    for (index, body) in objects.iter().enumerate() {
        offsets.push(out.len());
        out.push_str(&format!("{} 0 obj\n{body}\nendobj\n", index + 1));
    }
    let xref = out.len();
    out.push_str(&format!(
        "xref\n0 {}\n0000000000 65535 f \n",
        objects.len() + 1
    ));
    for offset in offsets {
        out.push_str(&format!("{offset:010} 00000 n \n"));
    }
    out.push_str(&format!(
        "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
        objects.len() + 1
    ));
    out.into_bytes()
}

/// The page that the one passage with `word` records.
fn page_of(hits: &[SearchHit], word: &str) -> serde_json::Value {
    let hit = hits.iter().find(|h| h.text.contains(word)).unwrap();
    hit.metadata.as_ref().unwrap()["location"]["page"].clone()
}

/// The recorded rectangles of that passage.
fn lines_of(hits: &[SearchHit], word: &str) -> String {
    let page = page_of(hits, word);
    assert!(page.get("region_missing").is_none(), "{page}");
    page["lines"].as_str().unwrap().to_owned()
}

#[tokio::test]
async fn a_passage_in_parts_keeps_the_rectangles_of_its_lines() {
    let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
        eprintln!("UNAVAILABLE: requires MUNARIUM_TEST_DATABASE_URL");
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("staging")).unwrap();
    let mut f = fixture(&url, dir.path()).await;
    // Every document has one passage. Which part a version keeps then does
    // not depend on the order of the random document IDs.
    f.ctx.part_passages = Some(20);
    let put_pdf = async |f: &Fixture, word: &str| {
        let bytes = two_lines(&format!("{word} harbor letter"), "kept for the archive");
        let path = format!("notes/{word}.pdf");
        let put = f.pg.put_source("", "application/pdf", &path, None, &bytes);
        let id = put.await.unwrap().0;
        f.pg.bind_sources_with_origin(&f.collection, std::slice::from_ref(&id), None, false)
            .await
            .unwrap();
        id
    };
    for i in 0..12 {
        f.put(&format!("n{i}"), &format!("orchid number{i}")).await;
    }
    let first_pdf = put_pdf(&f, "saffron").await;

    // A version as a release before rectangles left it, in PostgreSQL and in
    // its artifact. The build stops before it seals, and the copy then seals
    // what the rows hold.
    f.ctx.faults = Some(Arc::new(|phase| match phase {
        BuildPhase::AfterLogicalCommit => Err(munarium_core::KernelError::Storage("stop".into())),
        _ => Ok(()),
    }));
    f.queued_within(1, Some(1_000), None).await.unwrap_err();
    f.ctx.faults = None;
    let tenant = f.ctx.catalog.tenant_id();
    let rows: String = sqlx::query_scalar("SELECT id FROM index_versions WHERE tenant_id = $1")
        .bind(tenant)
        .fetch_one(f.pg.pool())
        .await
        .unwrap();
    for statement in [
        "UPDATE chunk_provenance SET metadata = metadata #- '{location,page,lines}'
          WHERE tenant_id = $1",
        "UPDATE index_filter_sources SET passages = NULL, passages_sha256 = NULL
          WHERE tenant_id = $1",
    ] {
        sqlx::query(statement)
            .bind(tenant)
            .execute(f.pg.pool())
            .await
            .unwrap();
    }
    f.copy(&rows).await;
    f.promote(&rows).await;
    f.activate(&rows).await;
    let page = page_of(&f.search(&rows, "saffron harbor").await.unwrap(), "saffron");
    assert!(page["number"] == 1 && page.get("lines").is_none(), "{page}");

    // The next build reads the first PDF into a part of its own, together
    // with two new ones, and keeps what did not change.
    put_pdf(&f, "juniper").await;
    put_pdf(&f, "lantern").await;
    let second = f.queued(2, Some(1)).await.index_version_id;
    assert!(f.pg.in_parts(&second).await.unwrap());
    let changed = f.pg.changed_documents(&f.collection, &rows, &second).await;
    assert!(changed.unwrap().contains(&first_pdf));
    let head = f.promote(&second).await;
    let parts = f.ctx.catalog.parts(&second, &head.artifact_id);
    let parts = parts.await.unwrap();
    assert!(parts.iter().any(|p| p.index_version_id == rows));
    f.activate(&second).await;
    let found = f.search(&second, "saffron harbor").await.unwrap();
    let expected = lines_of(&found, "saffron");
    assert_eq!(expected.split(';').count(), 2, "{expected}");

    // The first PDF now comes from a part that the next version keeps, and the
    // last one from a part that it seals itself.
    put_pdf(&f, "meadow").await;
    let third = f.queued(3, Some(1)).await.index_version_id;
    let head = f.promote(&third).await;
    let parts = f.ctx.catalog.parts(&third, &head.artifact_id);
    let parts = parts.await.unwrap();
    assert!(parts.iter().any(|p| p.index_version_id == second));
    f.activate(&third).await;
    let found = f.search(&third, "saffron harbor").await.unwrap();
    assert_eq!(lines_of(&found, "saffron"), expected);
    let found = f.search(&third, "meadow harbor").await.unwrap();
    assert_eq!(lines_of(&found, "meadow").split(';').count(), 2);
}

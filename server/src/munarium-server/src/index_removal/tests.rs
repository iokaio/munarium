// SPDX-License-Identifier: Apache-2.0
use super::*;
use munarium_datastore::store::ArtifactStore;
use munarium_retrieval::mirror::LocalStoreFactory;
use munarium_store_pg::artifacts::{ArtifactCatalog, BindingSlot, NewArtifact};

const DAY: f64 = 24.0 * 3600.0;

#[derive(Debug)]
struct Broken;

impl ArtifactStoreFactory for Broken {
    fn store_for_prefix(&self, _: &str) -> Result<Arc<dyn ArtifactStore>> {
        Err(KernelError::Storage("no answer".into()))
    }
}

#[test]
fn sessions_without_an_end_need_a_retention_by_the_deployer() {
    let unset = crate::settings::DATASTORE_RETIRED_RETENTION.text_or("unset");
    assert!(pinned_for_ever(0, &unset));
    assert!(!pinned_for_ever(0, "86400"));
    assert!(!pinned_for_ever(1800, &unset));
}

/// The files of an old version stay for the recovery window, go after it,
/// also when the store did not answer at first, and what a late build writes
/// goes with the second look.
#[tokio::test]
async fn files_of_an_old_version_go_after_the_recovery_window() {
    let Some((_db, url)) = crate::quota_tests::isolated_database().await else {
        return;
    };
    let pg = munarium_store_pg::PgStore::connect(&url, "t").await;
    let pool = pg.unwrap().pool().clone();
    let sql = async |statement: &str| {
        sqlx::raw_sql(statement).execute(&pool).await.unwrap();
    };
    sql(
        "INSERT INTO index_versions (tenant_id, id, shape_ref, manifest, built_at)
         VALUES ('t', 'v1', 'article@1', '{}', now() - interval '9 days')",
    )
    .await;
    let catalog = ArtifactCatalog::new(pool.clone(), "t");
    let new = NewArtifact {
        index_version_id: "v1".into(),
        artifact_id: "a1".into(),
        engine_id: "e".into(),
        artifact_uri: "v1/t/a1".into(),
        artifact_manifest: serde_json::json!({}),
        artifact_plan: serde_json::json!({}),
        artifact_plan_sha256: "p".into(),
        format_version: 1,
        file_count: 1,
        bytes_len: 2,
        built_by: None,
        attempt_id: None,
        parts: Vec::new(),
    };
    catalog.insert_sealed(&new).await.unwrap();
    catalog.mark_verified("v1", "a1", "test").await.unwrap();
    let bound = catalog.bind_new("v1", BindingSlot::Serving, "a1", "test", None);
    bound.await.unwrap();
    sql(
        "UPDATE index_artifacts SET created_at = now() - interval '9 days',
                verified_at = now() - interval '9 days';
         UPDATE index_artifact_binding_events SET occurred_at = now() - interval '9 days'",
    )
    .await;

    let dir = tempfile::tempdir().unwrap();
    let files = Arc::new(LocalStoreFactory::new(dir.path()));
    let write = || {
        let store = files.store_for_prefix("v1/t/a1").unwrap();
        store.put_component("manifest.json", b"{}").unwrap();
    };
    let there = || dir.path().join("v1/t/a1").exists();
    write();
    let worker = |stores: Arc<dyn ArtifactStoreFactory>| Worker {
        pool: pool.clone(),
        stores,
        node: "r-1".into(),
        window: 7.0 * DAY,
        keep: Duration::from_secs(3600),
        at_once: 2,
    };
    let (works, broken) = (worker(files.clone()), worker(Arc::new(Broken)));
    let counts = Counts::default();
    let waiting = async || index_removals::waiting(&pool).await.unwrap();

    assert_eq!(works.give_up().await.unwrap(), 1);
    assert_eq!(works.give_up().await.unwrap(), 0, "not due again");
    assert!(catalog.is_given_up("v1").await.unwrap());
    works.remove_due(&counts).await.unwrap();
    assert!(there(), "inside the window");
    assert_eq!(waiting().await, (1, 2));

    sql("UPDATE index_artifact_removals SET released_at = released_at - interval '7 days'").await;
    broken.remove_due(&counts).await.unwrap_err();
    works.remove_due(&counts).await.unwrap();
    assert!(there(), "the first attempt still has its time");
    sql("UPDATE index_artifact_removals SET claimed_until = now() - interval '1 second'").await;
    works.remove_due(&counts).await.unwrap();
    assert!(!there());
    assert_eq!(waiting().await, (0, 0));

    write();
    works.remove_due(&counts).await.unwrap();
    assert!(there(), "the second look is not due");
    sql("UPDATE index_artifact_removals SET removed_at = removed_at - interval '7 days'").await;
    works.remove_due(&counts).await.unwrap();
    assert!(!there());
    let closed = "SELECT closed_at IS NOT NULL FROM index_artifact_removals";
    assert!(sqlx::query_scalar::<_, bool>(closed)
        .fetch_one(&pool)
        .await
        .unwrap());
    let count = |n: &AtomicU64| n.load(Relaxed);
    assert_eq!((count(&counts.removed), count(&counts.failed)), (1, 1));
}

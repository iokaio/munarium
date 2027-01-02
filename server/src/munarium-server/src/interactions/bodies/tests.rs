// SPDX-License-Identifier: Apache-2.0
use super::*;
use crate::interactions::{insert, InteractionRecord};
use munarium_store_objects::{audit_bodies::Settings, ObjectSourceStore};
use munarium_store_pg::{
    interaction_bodies as db,
    partitions::{cleanup_audit, expire_audit},
};

fn pending(tenant: &str) -> Pending {
    let mut item = Pending::legacy(InteractionRecord {
        tenant_id: tenant.into(),
        uid: "reader".into(),
        request_id: Uuid::new_v4().to_string(),
        session_id: None,
        plane: "rest",
        method: "POST".into(),
        route_template: None,
        runbook_ref: None,
        collection_ids: None,
        token_jti: None,
        owner: None,
        captured: [true, false],
        request: Some(json!({"bytes_len":1,"sha256":"user value"})),
        response: Some(crate::interactions::redacted()),
        status: Some(200),
        latency_ms: 0,
    });
    item.stamp.at -= chrono::Duration::days(20);
    item
}

#[tokio::test]
#[cfg_attr(not(munarium_test_database), ignore = "PostgreSQL required")]
async fn audit_object_range_roundtrip_and_recovery() {
    let (_db, cfg) = crate::datastore_jobs::drain_tests::isolated_postgres()
        .await
        .unwrap();
    let pg = munarium_store_pg::PgStore::connect(cfg.database_url.as_deref().unwrap(), "example")
        .await
        .unwrap();
    let pool = pg.pool();
    let backend = ObjectSourceStore::from_parts(
        Arc::new(object_store::memory::InMemory::new()),
        "s3",
        "test".into(),
    );
    let installation = Uuid::new_v4();
    let plan = Settings::new(
        65536,
        393216,
        2,
        Duration::from_secs(3),
        Duration::from_secs(2),
        Duration::from_secs(60),
    )
    .unwrap();
    let store = Storage::new(AuditBodies::new(&backend, installation, plan).unwrap());
    store.initialize_counter().await.unwrap();
    sqlx::query("INSERT INTO interaction_body_policy(destination,installation,provisioned) VALUES ('test',$1,true)")
        .bind(installation).execute(pool).await.unwrap();
    sqlx::query("SELECT interaction_body_placement(true)")
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("SELECT interaction_body_placement(false)")
        .execute(pool)
        .await
        .unwrap();
    // Use an expired range to exercise real detach and drop without a time delay.
    let range:Uuid=sqlx::query_scalar("INSERT INTO interaction_body_ranges(relation_name,lower_at,upper_at)
         SELECT relation_name,lower_at,upper_at FROM interaction_ranges WHERE relation_name='interactions_prior' RETURNING prefix")
        .fetch_one(pool).await.unwrap();
    let mut rows = vec![pending("one"), pending("two"), pending("one")];
    assert!(insert(pool, "test", &rows).await.is_err());
    prepare(&store, pool, &mut rows).await.unwrap();
    let key = |n: usize| {
        rows[n]
            .links
            .as_ref()
            .unwrap()
            .request
            .as_ref()
            .unwrap()
            .object
    };
    assert_eq!(key(0), key(2));
    assert_ne!(key(0), key(1));
    insert(pool, "test", &rows).await.unwrap();
    let (id,mut request,mut response,links,text):(String,Option<Value>,Option<Value>,Value,String)=
        sqlx::query_as("SELECT id,request,response,body_links,row_to_json(r)::text FROM interactions r WHERE tenant_id='one' LIMIT 1")
        .fetch_one(pool).await.unwrap();
    assert_ne!(request.as_ref().unwrap()["sha256"], "user value");
    assert_eq!(response, Some(crate::interactions::redacted()));
    assert!(Links::decode(links.clone(), "wrong").is_err());
    let links = Links::decode(links, &id).unwrap();
    assert!(links
        .hydrate(&store, "two", &mut request, &mut response)
        .await
        .is_err());
    links
        .hydrate(&store, "one", &mut request, &mut response)
        .await
        .unwrap();
    assert_eq!(request.unwrap()["sha256"], "user value");
    let archived = crate::interactions::archive::archive_row(Some(&store), "one", &id, text)
        .await
        .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&archived).unwrap()["request"]["sha256"],
        "user value"
    );
    let mut inventory = db::Inventory::new(pool).await.unwrap();
    let mut listed = Vec::new();
    store
        .visit_range(range, |k, n| {
            listed.push((k, n));
            Ok(())
        })
        .await
        .unwrap();
    listed.push((Uuid::new_v4(), 17));
    inventory.add(listed).await.unwrap();
    assert_eq!(inventory.totals(range).await.unwrap(), (17, 0));
    drop(inventory);
    db::analyze(pool).await.unwrap();
    assert!(db::attached(pool, &[range]).await.unwrap());
    assert_eq!(expire_audit(pool, 0).await.unwrap(), 1);
    assert!(!db::attached(pool, &[range]).await.unwrap());
    while cleanup_audit(pool).await.unwrap() {}
    assert!(!cleanup::sweep(pool, &store, 60.).await.unwrap());
    assert_eq!(store.counter().await.unwrap(), 0);
    sqlx::query(
        "UPDATE interaction_body_ranges SET observed_at=now()-interval '5 minutes',
        eligible_at=now()-interval '4 minutes' WHERE prefix=$1",
    )
    .bind(range)
    .execute(pool)
    .await
    .unwrap();
    store.begin_sweep(0).await.unwrap();
    assert!(cleanup::sweep(pool, &store, 60.).await.is_err());
    assert_eq!(store.counter().await.unwrap(), 1);
    let mut tx = pool.begin().await.unwrap();
    db::resume(&mut tx, 1).await.unwrap();
    tx.commit().await.unwrap();
    assert!(cleanup::sweep(pool, &store, 60.).await.unwrap());
    assert!(cleanup::sweep(pool, &store, 60.).await.unwrap());
    store.write(range, "one", &[b"late"]).await.unwrap();
    assert!(!cleanup::sweep(pool, &store, 60.).await.unwrap());
    sqlx::query("UPDATE interaction_body_ranges SET recheck_at=now() WHERE prefix=$1")
        .bind(range)
        .execute(pool)
        .await
        .unwrap();
    assert!(cleanup::sweep(pool, &store, 60.).await.unwrap());
    let removed: i64 =
        sqlx::query_scalar("SELECT removed FROM interaction_body_ranges WHERE prefix=$1")
            .bind(range)
            .fetch_one(pool)
            .await
            .unwrap();
    assert_eq!(removed, 3);
}

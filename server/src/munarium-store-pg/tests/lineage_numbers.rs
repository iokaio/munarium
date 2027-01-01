// SPDX-License-Identifier: Apache-2.0
//! Every write takes a number above all numbers of its lineage, whichever
//! version writes (migration 0145). PostgreSQL and the memory store agree.

use munarium_core::ledger::FactQuery;
use munarium_core::storage::{NewClaim, StorageBackend};
use munarium_core::KernelError;
use munarium_store_mem::MemStore;
use munarium_store_pg::PgStore;
use sqlx::{migrate::Migrator, postgres::PgConnectOptions, PgPool};

/// What a read of `version` at `pin` returns, without generated ids.
async fn view(store: &dyn StorageBackend, version: &str, pin: u64) -> Vec<String> {
    let query = FactQuery {
        as_of_seq: Some(pin),
        ..Default::default()
    };
    let mut out = Vec::new();
    for c in store.slice_facts(version, &query).await.unwrap() {
        out.push(format!("claim {} {}", c.value, c.seq));
    }
    for (key, a) in store.anchors(version, Some(pin)).await.unwrap() {
        out.push(format!("anchor {key} {}", a.seq));
    }
    for p in store.promises(version, Some(pin)).await.unwrap() {
        out.push(format!("promise {} {:?} {}", p.key, p.status, p.seq));
    }
    for t in store.counter_totals(version, Some(pin)).await.unwrap() {
        out.push(format!("counter {} {}", t.key, t.total));
    }
    out
}

/// A command on the child whose gates ran at `head` meets a conflict.
async fn refused(store: &dyn StorageBackend, child: &str, head: u64) {
    let claim = NewClaim::fact("child", "late", "x");
    let result = store
        .append_evaluated_claims(child, vec![claim], head, &[])
        .await;
    assert!(
        matches!(result, Err(KernelError::HeadConflict { expected, actual }) if expected == head && actual > head),
        "{result:?}"
    );
}

async fn parent_writes_do_not_change_the_past_of_a_child(store: &dyn StorageBackend) {
    let fact = |value: &str| NewClaim::fact("s", value, value);
    let parent = store.create_version(None, None).await.unwrap();
    store
        .append_claims(&parent, vec![fact("a"), fact("b")], None)
        .await
        .unwrap();
    let child = store.create_version(Some(&parent), None).await.unwrap();
    let sibling = store.create_version(Some(&parent), None).await.unwrap();
    store
        .append_claims(&child, vec![fact("c"), fact("d"), fact("e")], Some(2))
        .await
        .unwrap();
    store
        .register_promise(&child, "p", "setup", "x", None, None)
        .await
        .unwrap();
    assert_eq!(store.head(&child).await.unwrap(), 6);
    let mut past = Vec::new();
    for pin in 0..=6 {
        past.push(view(store, &child, pin).await);
    }

    // The head of the parent stays 2, so the caller's check still holds.
    let stored = store
        .append_claims(&parent, vec![fact("f"), fact("g")], Some(2))
        .await
        .unwrap();
    assert_eq!([stored[0].seq, stored[1].seq], [7, 8]);
    refused(store, &child, 6).await;
    let anchor = store
        .lock_anchor(&parent, "s", "a", "a", None, None)
        .await
        .unwrap();
    assert_eq!(anchor.seq, 9);
    refused(store, &child, 8).await;
    let promise = store
        .register_promise(&parent, "q", "setup", "x", None, None)
        .await
        .unwrap();
    assert_eq!(promise.seq, 10);
    refused(store, &child, 9).await;
    assert!(store.fulfill_promise(&child, "q").await.unwrap());
    assert_eq!(store.head(&parent).await.unwrap(), 11);
    store
        .record_counts(&parent, "n", "", 1, None)
        .await
        .unwrap();
    assert_eq!(store.head(&child).await.unwrap(), 12);

    // A sibling does not see these numbers of the child and stays above them.
    store.record_counts(&child, "n", "", 1, None).await.unwrap();
    assert_eq!(store.head(&sibling).await.unwrap(), 12);
    let claim = store
        .append_claim(&sibling, fact("h"), Some(12))
        .await
        .unwrap();
    assert_eq!(claim.seq, 14);
    for (pin, before) in past.iter().enumerate() {
        assert_eq!(&view(store, &child, pin as u64).await, before, "pin {pin}");
    }
}

#[tokio::test]
async fn memory() {
    parent_writes_do_not_change_the_past_of_a_child(&MemStore::new()).await;
}

#[tokio::test]
async fn postgres_with_and_without_earlier_rows() {
    let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
        eprintln!("SKIPPED: MUNARIUM_TEST_DATABASE_URL is unset");
        return;
    };
    let admin = PgPool::connect(&url).await.unwrap();
    let name = format!("numbers_{}", uuid::Uuid::new_v4().simple());
    sqlx::query(&format!("CREATE DATABASE {name}"))
        .execute(&admin)
        .await
        .unwrap();
    let options = url.parse::<PgConnectOptions>().unwrap().database(&name);
    let server = url.split('?').next().unwrap().rsplit_once('/').unwrap().0;
    let store_url = format!("{server}/{name}");
    let tasks = tokio::task::LocalSet::new();
    let result = tasks
        .run_until(async { tokio::task::spawn_local(upgrade(options, store_url)).await })
        .await;
    sqlx::query(&format!("DROP DATABASE {name} WITH (FORCE)"))
        .execute(&admin)
        .await
        .unwrap();
    result.unwrap();
}

async fn upgrade(options: PgConnectOptions, url: String) {
    let pool = PgPool::connect_with(options).await.unwrap();
    let mut before: Migrator = sqlx::migrate!("./migrations");
    before.migrations.to_mut().retain(|m| m.version < 145);
    before.run(&pool).await.unwrap();
    // A child with a fulfilled promise at 9, and a claim of its parent that got
    // a number below it before this migration.
    sqlx::raw_sql(
        "INSERT INTO tenants(id,slug) VALUES ('lake','lake');
         INSERT INTO memory_versions(tenant_id,id,parent_id,lineage_root_id)
          VALUES ('lake','parent',NULL,'parent'),('lake','child','parent','parent');
         INSERT INTO lineage_heads(tenant_id,lineage_root_id,current_seq) VALUES ('lake','parent',4);
         INSERT INTO claims(tenant_id,id,version_id,seq,claim_type,subject,key,value,status,provenance)
          VALUES ('lake','one','child',4,'fact','s','one','1','accepted','witnessed'),
                 ('lake','two','parent',3,'fact','s','two','2','accepted','witnessed');
         INSERT INTO anchors(tenant_id,id,version_id,detail_key,locked_value,seq)
          VALUES ('lake','anchor','child','s.one','1',5);
         INSERT INTO promises(tenant_id,id,version_id,key,kind,description,status,seq,fulfilled_seq)
          VALUES ('lake','promise','child','p','setup','x','fulfilled',6,9);
         INSERT INTO mesh_counters(tenant_id,version_id,key,scope_path,count,seq)
          VALUES ('lake','child','n','',1,7);",
    )
    .execute(&pool)
    .await
    .unwrap();
    let store = PgStore::connect(&url, "lake").await.unwrap();
    let heads: (i64, i64) = sqlx::query_as("SELECT current_seq,other_seq FROM lineage_heads")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(heads, (4, 9), "certified answers keep their current_seq");
    let past = view(&store, "child", 4).await;
    assert_eq!(past, ["claim 2 3", "claim 1 4"]);
    let claim = store
        .append_claim("parent", NewClaim::fact("s", "three", "3"), Some(3))
        .await
        .unwrap();
    assert_eq!(claim.seq, 10);
    assert_eq!(view(&store, "child", 4).await, past);

    parent_writes_do_not_change_the_past_of_a_child(&store).await;
}

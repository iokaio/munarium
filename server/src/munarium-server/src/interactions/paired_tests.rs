// SPDX-License-Identifier: Apache-2.0
use super::*;
use crate::datastore_jobs::drain_tests::isolated_postgres;
use munarium_store_pg::{
    audit_split::{receipts, Pair},
    PgStore,
};
use uuid::Uuid;

#[tokio::test]
#[cfg_attr(not(munarium_test_database), ignore = "PostgreSQL required")]
async fn paired_effect_is_atomic_and_replay_checks_the_result() {
    let (_work, w) = isolated_postgres().await.unwrap();
    let (_audit, a) = isolated_postgres().await.unwrap();
    let work = PgStore::connect(w.database_url.as_deref().unwrap(), "example")
        .await
        .unwrap();
    let audit = PgStore::connect(a.database_url.as_deref().unwrap(), "example")
        .await
        .unwrap();
    let w = work.pool();
    let a = audit.pool();
    let (work_id, audit_id, installation, manifest) = (
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
    );
    for (pool, site) in [(w, work_id), (a, audit_id)] {
        sqlx::query("INSERT INTO audit_site(site,installation,work_site,audit_site,epoch,generation,ready,manifest)
            VALUES ($1,$2,$3,$4,1,1,true,$5)").bind(site).bind(installation).bind(work_id).bind(audit_id).bind(manifest).execute(pool).await.unwrap();
        sqlx::query(
            "INSERT INTO audit_generations(generation,writer,owner_site,sealed)
                     VALUES(0,$1,$1,true),(1,$2,$2,false)",
        )
        .bind(work_id)
        .bind(audit_id)
        .execute(pool)
        .await
        .unwrap();
    }
    let route = Route::open(Arc::new(Pair {
        work: w.clone(),
        audit: a.clone(),
    }))
    .await
    .unwrap();
    let mut item = Pending::legacy(InteractionRecord {
        tenant_id: "red".into(),
        uid: "writer".into(),
        request_id: "r".into(),
        session_id: None,
        plane: "rest",
        method: "POST /v1/collections".into(),
        route_template: None,
        runbook_ref: None,
        collection_ids: None,
        token_jti: None,
        owner: None,
        captured: [false; 2],
        request: None,
        response: None,
        status: None,
        latency_ms: 1,
    });
    item.phase = Phase::Admission;
    item.stamp.admitted_as = Some("red".into());
    let destination = route.destination();
    write_batch(
        destination,
        "fixture",
        std::slice::from_ref(&item),
        Some(&route),
    )
    .await
    .unwrap();
    let effect = receipts::Effect {
        coverage: route.active.clone(),
        tenant: "red".into(),
        id: item.stamp.id.clone(),
        at: item.stamp.at,
    };
    let (_guard, client) = client::channel();
    let mut reconciler = Reconciler::default();
    client
        .with_effect(Some(effect))
        .scope(async {
            let mut tx = w.begin().await.unwrap();
            receipts::record(&mut tx, "red", "version", "create")
                .await
                .unwrap();
            tx.rollback().await.unwrap();
            let n: i64 = sqlx::query_scalar("SELECT count(*) FROM audit_effect_receipts")
                .fetch_one(w)
                .await
                .unwrap();
            assert_eq!(n, 0);
            let mut tx = w.begin().await.unwrap();
            assert!(receipts::record(&mut tx, "blue", "version", "create")
                .await
                .is_err());
            receipts::record(&mut tx, "red", "version", "create")
                .await
                .unwrap();
            tx.commit().await.unwrap();
        })
        .await;
    assert_eq!(reconciler.step(&route).await.unwrap(), 0);
    item.phase = Phase::Result;
    item.row.status = Some(201);
    item.response = Some("123".into());
    for _ in 0..2 {
        write_batch(
            destination,
            "fixture",
            std::slice::from_ref(&item),
            Some(&route),
        )
        .await
        .unwrap();
    }
    item.response = Some("456".into());
    assert!(write_batch(
        destination,
        "fixture",
        std::slice::from_ref(&item),
        Some(&route)
    )
    .await
    .is_err());
    assert_eq!(reconciler.step(&route).await.unwrap(), 1);
    assert_eq!(reconciler.step(&route).await.unwrap(), 0);
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM interactions WHERE tenant_id='red'")
        .fetch_one(w)
        .await
        .unwrap();
    assert_eq!(n, 0);
    sqlx::query("UPDATE audit_site SET ready=false")
        .execute(a)
        .await
        .unwrap();
    assert!(route.begin_batch().await.is_err());
}

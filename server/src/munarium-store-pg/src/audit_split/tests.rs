// SPDX-License-Identifier: Apache-2.0
use super::*;
use crate::own_database::Database;

#[tokio::test]
async fn audit_generations_preserve_local_history_and_reject_mixed_cursors() {
    let Some((db, w)) = Database::create().await else {
        return;
    };
    let (peer, a) = Database::create().await.unwrap();
    let pair = Pair {
        work: w.pool().clone(),
        audit: a.pool().clone(),
    };
    let mut fence = w.pool().begin().await.unwrap();
    sqlx::query(
        "LOCK TABLE audit_site,audit_generations,audit_effect_receipts IN ACCESS EXCLUSIVE MODE",
    )
    .execute(&mut *fence)
    .await
    .unwrap();
    let mut single = w.pool().begin().await.unwrap();
    sqlx::query("SET LOCAL lock_timeout='500ms'")
        .execute(&mut *single)
        .await
        .unwrap();
    let zero: i64 = sqlx::query_scalar(
        "INSERT INTO interactions(tenant_id,id,uid,plane,method,created_at,request,status)
       VALUES ('tenant','a','u','rest','GET',now(), '123',200) RETURNING audit_generation",
    )
    .fetch_one(&mut *single)
    .await
    .unwrap();
    assert_eq!(zero, 0);
    single.commit().await.unwrap();
    fence.rollback().await.unwrap();
    let receipts: i64 = sqlx::query_scalar("SELECT count(*) FROM audit_effect_receipts")
        .fetch_one(w.pool())
        .await
        .unwrap();
    assert_eq!(receipts, 0);

    let work = Uuid::new_v4();
    let audit = Uuid::new_v4();
    let installation = Uuid::new_v4();
    let manifest = Uuid::new_v4();
    for (site, db) in [(work, w.pool()), (audit, a.pool())] {
        sqlx::query("INSERT INTO audit_site(site,installation,work_site,audit_site,epoch,generation,ready,manifest)
            VALUES ($1,$2,$3,$4,1,1,true,$5)").bind(site).bind(installation).bind(work).bind(audit).bind(manifest).execute(db).await.unwrap();
        sqlx::query("INSERT INTO audit_generations(generation,writer,owner_site,sealed) VALUES(0,$1,$1,true),(1,$2,$2,false)")
            .bind(work).bind(audit).execute(db).await.unwrap();
    }
    let at: DateTime<Utc> = sqlx::query_scalar(
        "SELECT created_at FROM interactions WHERE tenant_id='tenant' AND id='a'",
    )
    .fetch_one(w.pool())
    .await
    .unwrap();
    sqlx::query("INSERT INTO interactions(tenant_id,id,uid,plane,method,created_at,request,status,audit_generation)
        VALUES ('tenant','a','u','rest','GET',$1,'123',200,0),
        ('tenant','b','u','rest','GET',$1,'456',501,1),
        ('other','c','u','rest','GET',$1,'789',501,1)")
        .bind(at).execute(a.pool()).await.unwrap();
    let mut filter = Filter {
        tenant: "tenant",
        uid: None,
        session: None,
        runbook: None,
        from: None,
        until: None,
        errors_only: false,
        bodies: false,
    };
    let (cov, rows) = pair.page(&filter, None, None, 3).await.unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].key.1, "b");
    assert!(rows[0].data["request"].is_null());
    assert_eq!(rows[1].site, work);
    let (_, next) = pair
        .page(&filter, Some(cov.manifest), Some(&rows[0].key), 1)
        .await
        .unwrap();
    assert_eq!(next[0].key.1, "a");
    // One-sided changes must fail even with matching epochs and manifest IDs.
    sqlx::query("UPDATE audit_generations SET owner_site=$1 WHERE generation=0")
        .bind(audit)
        .execute(w.pool())
        .await
        .unwrap();
    assert!(pair.page(&filter, None, None, 3).await.is_err());
    sqlx::query("UPDATE audit_generations SET owner_site=$1 WHERE generation=0")
        .bind(work)
        .execute(w.pool())
        .await
        .unwrap();
    let transferred = Uuid::new_v4();
    for db in [w.pool(), a.pool()] {
        sqlx::query("INSERT INTO audit_copies(generation,lower_at,upper_at,target_site,digest,verified,transferred)
                     VALUES(0,$1::timestamptz-interval '1 second',$1::timestamptz+interval '1 second',$2,$3,true,true)")
            .bind(at).bind(audit).bind(vec![0u8;32]).execute(db).await.unwrap();
    }
    sqlx::query("UPDATE audit_copies SET transferred=false")
        .execute(a.pool())
        .await
        .unwrap();
    assert!(pair.page(&filter, None, None, 3).await.is_err());
    sqlx::query("UPDATE audit_copies SET transferred=true")
        .execute(a.pool())
        .await
        .unwrap();
    for db in [w.pool(), a.pool()] {
        sqlx::query("UPDATE audit_site SET manifest=$1")
            .bind(transferred)
            .execute(db)
            .await
            .unwrap();
    }
    assert!(pair
        .page(&filter, Some(cov.manifest), Some(&rows[0].key), 1)
        .await
        .is_err());
    filter.bodies = true;
    let (_, moved) = pair.page(&filter, None, None, 3).await.unwrap();
    assert_eq!(moved.len(), 2);
    assert_eq!(moved[1].site, audit);
    assert_eq!(moved[1].data["request"], 123);
    assert!(pair
        .page(&filter, Some(Uuid::new_v4()), None, 3)
        .await
        .is_err());
    sqlx::query("UPDATE audit_site SET epoch=2")
        .execute(a.pool())
        .await
        .unwrap();
    assert!(pair.page(&filter, None, None, 3).await.is_err());
    db.drop(w).await;
    peer.drop(a).await;
}

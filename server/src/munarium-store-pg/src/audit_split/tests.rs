// SPDX-License-Identifier: Apache-2.0
use super::*;
use crate::own_database::Database;

#[test]
fn sparse_reader_merges_adjacent_copies_but_preserves_gaps_and_generations() {
    let at = |n| DateTime::from_timestamp(n, 0);
    let mut windows: Vec<Window> = (0..500)
        .rev()
        .map(|n| (vec![0, 2], at(n), at(n + 1)))
        .collect();
    windows[0].2 = None;
    windows.push((vec![0], at(-1), at(0)));
    windows.push((vec![0], None, at(-2)));
    merge_adjacent(&mut windows);
    assert_eq!(
        windows,
        [
            (vec![0, 2], at(0), None),
            (vec![0], at(-1), at(0)),
            (vec![0], None, at(-2)),
        ]
    );
}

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
        ('tenant','b','u','rest','GET',$1,'null',501,1),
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
    assert_eq!(moved[0].data.get("request"), Some(&serde_json::Value::Null));
    assert!(moved[0].data.get("response").is_none());
    assert!(pair
        .page(&filter, Some(Uuid::new_v4()), None, 3)
        .await
        .is_err());
    // Five days of retained copies, only the oldest hour still owned here.
    let begin = at + chrono::Duration::hours(2);
    let edge = begin + chrono::Duration::hours(1);
    let end = begin + chrono::Duration::days(5);
    let manifest = Uuid::new_v4();
    for db in [w.pool(), a.pool()] {
        sqlx::query(
            "INSERT INTO interactions(tenant_id,id,uid,plane,method,created_at,status)
            SELECT 'volume','k'||n,'u','rest','GET',$1::timestamptz+n*interval '5 seconds',200
              FROM generate_series(0,86399) n",
        )
        .bind(begin)
        .execute(db)
        .await
        .unwrap();
        sqlx::query("ANALYZE interactions")
            .execute(db)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO audit_copies(generation,lower_at,upper_at,target_site,digest,verified)
                     VALUES(0,$1,$2,$3,$4,true),(0,$1::timestamptz+interval '1 day',$2,$3,$4,true)",
        )
        .bind(edge)
        .bind(end)
        .bind(audit)
        .bind(vec![1u8; 32])
        .execute(db)
        .await
        .unwrap();
        transfer(db, 0, edge, manifest).await.unwrap();
        assert!(
            transfer(db, 0, edge + chrono::Duration::days(1), Uuid::new_v4())
                .await
                .is_err()
        );
    }
    filter.tenant = "volume";
    filter.bodies = false;
    filter.from = Some(begin);
    filter.until = Some(end);
    let (_, recent) = pair.page(&filter, None, None, 16).await.unwrap();
    assert_eq!(recent.len(), 16);
    assert!(recent.iter().all(|r| r.site == audit));
    let (_, oldest) = pair
        .page(&filter, Some(manifest), Some(&(edge, String::new())), 16)
        .await
        .unwrap();
    assert_eq!(oldest.len(), 16);
    assert!(oldest.iter().all(|r| r.site == work && r.key.0 < edge));
    let explain = format!("EXPLAIN (ANALYZE,BUFFERS,COSTS OFF) {PAGE_SQL}");
    for (db, lo, hi) in [(w.pool(), begin, edge), (a.pool(), edge, end)] {
        let plan: Vec<String> = sqlx::query_scalar(&explain)
            .bind("volume")
            .bind(None::<&str>)
            .bind(None::<&str>)
            .bind(None::<&str>)
            .bind(lo)
            .bind(hi)
            .bind(false)
            .bind(false)
            .bind(None::<DateTime<Utc>>)
            .bind(None::<&str>)
            .bind(if lo == begin {
                vec![0i64]
            } else {
                vec![0i64, 1]
            })
            .bind(16i64)
            .fetch_all(db)
            .await
            .unwrap();
        println!("{}", plan.join("\n"));
        assert!(plan
            .iter()
            .any(|line| line.contains("Index") && line.contains("interactions_r_")));
    }
    sqlx::query("UPDATE audit_site SET epoch=2")
        .execute(a.pool())
        .await
        .unwrap();
    assert!(pair.page(&filter, None, None, 3).await.is_err());
    db.drop(w).await;
    peer.drop(a).await;
}

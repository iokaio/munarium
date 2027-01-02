// SPDX-License-Identifier: Apache-2.0
use super::*;
use sqlx::PgPool;

async fn present(pool: &PgPool) -> String {
    sqlx::query_scalar(
        "SELECT relation_name::text FROM interaction_ranges
        WHERE lower_at<=now() AND upper_at>now()",
    )
    .fetch_one(pool)
    .await
    .unwrap()
}

#[tokio::test]
#[cfg_attr(not(munarium_test_database), ignore = "PostgreSQL required")]
async fn ranges_recover_after_time_offline_while_parent_is_read() {
    let (_db, cfg) = crate::datastore_jobs::drain_tests::isolated_postgres()
        .await
        .unwrap();
    let first = crate::AppState::new(cfg.clone()).await.unwrap();
    let pool = first.pg_pool().unwrap();
    let mut reader = pool.begin().await.unwrap();
    sqlx::query("SELECT * FROM interactions LIMIT 1")
        .execute(&mut *reader)
        .await
        .unwrap();
    let horizon:bool=sqlx::query_scalar(
        "SELECT prepare_interaction_ranges(now()+interval '6 weeks',true) >= now()+interval '7 weeks'")
        .fetch_one(pool).await.unwrap();
    assert!(horizon);
    reader.rollback().await.unwrap();
    // Every startup uses the same helper to fill any gap before readiness.
    let next = crate::AppState::new(cfg).await.unwrap();
    assert!(!present(next.pg_pool().unwrap()).await.is_empty());
}

#[tokio::test]
#[cfg_attr(not(munarium_test_database), ignore = "PostgreSQL required")]
async fn concurrent_servers_repair_a_missing_range_once() {
    let (_db, cfg) = crate::datastore_jobs::drain_tests::isolated_postgres()
        .await
        .unwrap();
    let first = crate::AppState::new(cfg.clone()).await.unwrap();
    let second = crate::AppState::new(cfg).await.unwrap();
    let pool = first.pg_pool().unwrap();
    let name = present(pool).await;
    assert!(name.starts_with("interactions_r_") && name[15..].bytes().all(|b| b.is_ascii_digit()));
    sqlx::query(&format!("DROP TABLE {name}"))
        .execute(pool)
        .await
        .unwrap();
    async fn call(service: &crate::AppState) -> Result<Ticket, crate::error::CustomError> {
        let row = InteractionRecord {
            captured: [false; 2],
            tenant_id: "repair".into(),
            uid: "operator".into(),
            session_id: None,
            request_id: uuid::Uuid::new_v4().to_string(),
            plane: "rest",
            method: "POST /v1/repair".into(),
            route_template: None,
            runbook_ref: None,
            collection_ids: None,
            token_jti: None,
            owner: None,
            request: None,
            response: None,
            status: None,
            latency_ms: 0,
        };
        Ticket::begin(&service.interactions_tx, row, true).await
    }
    let (a, b) = tokio::join!(call(&first), call(&second));
    assert!(a.is_ok() && b.is_ok());
    let count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM interaction_admissions WHERE tenant_id='repair'")
            .fetch_one(pool)
            .await
            .unwrap();
    assert_eq!(count, 2);
}

#[tokio::test]
#[cfg_attr(not(munarium_test_database), ignore = "PostgreSQL required")]
async fn retention_waits_for_holds_and_unfinished_requests() {
    let (_db, cfg) = crate::datastore_jobs::drain_tests::isolated_postgres()
        .await
        .unwrap();
    let state = crate::AppState::new(cfg).await.unwrap();
    let pool = state.pg_pool().unwrap();
    sqlx::raw_sql("INSERT INTO interactions (tenant_id,id,created_at,uid,plane,method) VALUES
       ('t','held',now()-interval '20 days','u','rest','GET');
       INSERT INTO interaction_holds SELECT tenant_id,id,created_at FROM interactions WHERE tenant_id='t';
       INSERT INTO interaction_admissions VALUES ('t','pending',now()-interval '20 days','u','r','rest','POST','test');")
        .execute(pool).await.unwrap();
    let retire = || {
        sqlx::query_scalar::<_, i64>(
            "SELECT retire_interaction_ranges(clock_timestamp()-interval '1 millisecond')",
        )
        .fetch_one(pool)
    };
    assert_eq!(retire().await.unwrap(), 0);
    sqlx::query("DELETE FROM interaction_holds WHERE tenant_id='t'")
        .execute(pool)
        .await
        .unwrap();
    assert_eq!(retire().await.unwrap(), 0);
    sqlx::query("DELETE FROM interaction_admissions WHERE tenant_id='t'")
        .execute(pool)
        .await
        .unwrap();
    assert_eq!(retire().await.unwrap(), 1);
}

#[tokio::test]
#[cfg_attr(not(munarium_test_database), ignore = "PostgreSQL required")]
async fn audit_retirement_retries_after_busy_insert() {
    use munarium_store_pg::partitions::expire_audit;
    let (_db, cfg) = crate::datastore_jobs::drain_tests::isolated_postgres()
        .await
        .unwrap();
    let state = crate::AppState::new(cfg).await.unwrap();
    let pool = state.pg_pool().unwrap();
    let mut writer = pool.begin().await.unwrap();
    sqlx::query("INSERT INTO interactions (tenant_id,id,uid,plane,method) VALUES('example','new','reader','rest','GET')")
        .execute(&mut *writer).await.unwrap();
    assert!(expire_audit(pool, 0).await.is_err());
    writer.commit().await.unwrap();
    assert_eq!(expire_audit(pool, 0).await.unwrap(), 1);
}

#[tokio::test]
#[cfg_attr(not(munarium_test_database), ignore = "PostgreSQL required")]
async fn detached_range_resumes_cleanup_outside_parent_lock() {
    use munarium_store_pg::partitions::{cleanup_audit, expire_audit};
    let (_db, cfg) = crate::datastore_jobs::drain_tests::isolated_postgres()
        .await
        .unwrap();
    // Drive each cleanup transaction explicitly. Starting a Server would
    // race these checkpoints with its startup maintenance sweep.
    let store =
        munarium_store_pg::PgStore::connect(cfg.database_url.as_deref().unwrap(), "example")
            .await
            .unwrap();
    let pool = store.pool();
    sqlx::raw_sql("INSERT INTO interactions (tenant_id,id,created_at,uid,plane,method)
            VALUES ('example','old',now()-interval '20 days','reader','rest','GET');
        INSERT INTO audit_export_events(source,tenant_id,row_key,recorded_at,metadata)
        SELECT 'interactions',tenant_id,id,created_at,'{}'::jsonb FROM interactions WHERE tenant_id='example'")
        .execute(pool).await.unwrap();
    let mut blocked = pool.begin().await.unwrap();
    sqlx::query("LOCK TABLE audit_export_events IN SHARE MODE")
        .execute(&mut *blocked)
        .await
        .unwrap();
    assert_eq!(expire_audit(pool, 0).await.unwrap(), 1);
    blocked.rollback().await.unwrap();
    // A different worker can resume after the detach transaction committed.
    let mut reader = pool.begin().await.unwrap();
    sqlx::query("SELECT * FROM interactions_prior")
        .execute(&mut *reader)
        .await
        .unwrap();
    assert!(sqlx::query(
        "INSERT INTO interaction_holds SELECT tenant_id,id,created_at FROM interactions_prior"
    )
    .execute(pool)
    .await
    .is_err());
    let visible = || {
        sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT FROM audit_export_events WHERE source='interactions' AND metadata IS NOT NULL)").fetch_one(pool)
    };
    assert!(visible().await.unwrap());
    assert!(cleanup_audit(pool).await.unwrap());
    assert!(!visible().await.unwrap());
    assert!(cleanup_audit(pool).await.unwrap());
    assert!(cleanup_audit(pool).await.is_err());
    reader.commit().await.unwrap();
    assert!(cleanup_audit(pool).await.unwrap());
    assert!(!cleanup_audit(pool).await.unwrap());
}

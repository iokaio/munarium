// SPDX-License-Identifier: Apache-2.0
//! Exercise the schema independently of the feature switch. The SQL that
//! marks a purge is also used by replicas that predate Code Mode.

const STORE: &str = "INSERT INTO mcp_compute_programs
    (tenant_id, evidence_id, invocation_id, program) VALUES ($1, 'same-id', $2, $3)";
const PURGE: &str = "UPDATE evidence_artifacts SET state='purged', purged_at=now()
    WHERE tenant_id=$1 AND evidence_id='same-id' AND purged_at IS NULL";

async fn count(pool: &sqlx::PgPool, tenant: &str) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM mcp_compute_programs WHERE tenant_id=$1")
        .bind(tenant)
        .fetch_one(pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn programs_follow_purge_and_hold_across_replicas() {
    let Some((_db, url)) = crate::quota_tests::isolated_database().await else {
        return;
    };
    let store = munarium_store_pg::PgStore::connect(&url, "first")
        .await
        .unwrap();
    let pool = store.pool();
    for tenant in ["first", "held", "other"] {
        sqlx::query(
            "INSERT INTO evidence_artifacts
            (tenant_id,evidence_id,state,manifest,domain_key,logical_result_hash,
             artifact_hash,bytes_len,media_type,kind,access_level,blob_path)
            VALUES ($1,'same-id','committed','{}','k','l','a',1,'csv','table',1,'path')",
        )
        .bind(tenant)
        .execute(pool)
        .await
        .unwrap();
    }
    // Insertion holds the row until commit, even under READ COMMITTED.
    let mut writing = pool.begin().await.unwrap();
    sqlx::query(STORE)
        .bind("first")
        .bind("i1")
        .bind(b"a\0b".as_slice())
        .execute(&mut *writing)
        .await
        .unwrap();
    let mut purging = pool.begin().await.unwrap();
    sqlx::query("SET LOCAL lock_timeout='100ms'")
        .execute(&mut *purging)
        .await
        .unwrap();
    let blocked = sqlx::query(PURGE)
        .bind("first")
        .execute(&mut *purging)
        .await
        .unwrap_err();
    assert_eq!(
        blocked.as_database_error().unwrap().code().as_deref(),
        Some("55P03")
    );
    purging.rollback().await.unwrap();
    writing.commit().await.unwrap();
    for tenant in ["held", "other"] {
        sqlx::query(STORE)
            .bind(tenant)
            .bind(tenant)
            .bind(b"source".as_slice())
            .execute(pool)
            .await
            .unwrap();
    }
    sqlx::query(PURGE)
        .bind("first")
        .execute(pool)
        .await
        .unwrap();
    assert_eq!(count(pool, "first").await, 0);
    let late = sqlx::query(STORE)
        .bind("first")
        .bind("i2")
        .bind(b"late".as_slice())
        .execute(pool)
        .await
        .unwrap_err();
    assert_eq!(
        late.as_database_error().unwrap().code().as_deref(),
        Some("23514")
    );
    // A hold racing with an older replica's purge preserves the program
    // until the hold ends. Lifting an ordinary hold does not erase it.
    let hold = "UPDATE evidence_artifacts SET legal_hold=$1 WHERE tenant_id IN ('held','other')";
    sqlx::query(hold).bind(true).execute(pool).await.unwrap();
    sqlx::query(PURGE).bind("held").execute(pool).await.unwrap();
    assert_eq!(count(pool, "held").await, 1);
    sqlx::query(hold).bind(false).execute(pool).await.unwrap();
    assert_eq!(count(pool, "held").await, 0);
    assert_eq!(count(pool, "other").await, 1);
    // Both transactions must see the state committed by the winner. Observe
    // the wait on PostgreSQL itself so scheduling cannot turn this into two
    // sequential requests.
    for purge_first in [false, true] {
        let tenant = if purge_first { "purger" } else { "writer" };
        sqlx::query(
            "INSERT INTO evidence_artifacts
            (tenant_id,evidence_id,state,manifest,domain_key,logical_result_hash,
             artifact_hash,bytes_len,media_type,kind,access_level,blob_path)
            VALUES ($1,'same-id','committed','{}','k','l','a',1,'csv','table',1,'path')",
        )
        .bind(tenant)
        .execute(pool)
        .await
        .unwrap();
        let mut tx = pool.begin().await.unwrap();
        let mut other = pool.acquire().await.unwrap();
        let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *other)
            .await
            .unwrap();
        let insert = || {
            sqlx::query(STORE)
                .bind(tenant)
                .bind(tenant)
                .bind(b"source".as_slice())
        };
        let purge = || sqlx::query(PURGE).bind(tenant);
        let (first, second) = if purge_first {
            (purge(), insert())
        } else {
            (insert(), purge())
        };
        first.execute(&mut *tx).await.unwrap();
        let waiting = tokio::spawn(async move { second.execute(&mut *other).await });
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while !sqlx::query_scalar::<_, bool>(
                "SELECT pg_backend_pid() = ANY(pg_blocking_pids($1))",
            )
            .bind(pid)
            .fetch_one(&mut *tx)
            .await
            .unwrap()
            {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        tx.commit().await.unwrap();
        let result = waiting.await.unwrap();
        if purge_first {
            assert_eq!(
                result
                    .unwrap_err()
                    .as_database_error()
                    .unwrap()
                    .code()
                    .as_deref(),
                Some("23514")
            );
        } else {
            assert_eq!(result.unwrap().rows_affected(), 1);
        }
        assert_eq!(count(pool, tenant).await, 0);
    }
    pool.close().await;
}

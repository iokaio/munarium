// SPDX-License-Identifier: Apache-2.0
//! Turns of one session from a 1.6 and a 1.7 Server at the same time.
use munarium_store_pg::{
    session_turns::{record, NewTurn},
    PgStore,
};
use serde_json::json;
use std::time::Duration;

/// The statement of 1.6. It does not lock the session.
const RELEASED: &str = "INSERT INTO session_turns
     (tenant_id, session_id, ordinal, uid, query, collections_searched, hits, envelope)
     VALUES ($1, 's', (SELECT COALESCE(MAX(ordinal), 0) + 1 FROM session_turns
                        WHERE tenant_id = $1 AND session_id = 's'), 'u', 'old', '{}', '[]', '[]')";

#[tokio::test]
async fn a_turn_takes_the_next_number_if_a_released_server_was_faster() {
    let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
        eprintln!("SKIPPED: MUNARIUM_TEST_DATABASE_URL is unset");
        return;
    };
    let tenant = format!("turns-{}", uuid::Uuid::new_v4().simple());
    let store = PgStore::connect(&url, &tenant).await.unwrap();
    let pool = store.pool().clone();
    sqlx::query(
        "INSERT INTO sessions (tenant_id, id, uid, runbook_ref, access_level)
         VALUES ($1, 's', 'u', 'r@1.0.0', 0)",
    )
    .bind(&tenant)
    .execute(&pool)
    .await
    .unwrap();

    let mut released = pool.begin().await.unwrap();
    sqlx::query(RELEASED)
        .bind(&tenant)
        .execute(&mut *released)
        .await
        .unwrap();
    let holder: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *released)
        .await
        .unwrap();
    let turn = NewTurn {
        tenant: &tenant,
        session: "s",
        uid: "u",
        query: "new",
        collections: &[],
        hits: json!([]),
        envelopes: json!([]),
        completion: None,
        hierarchy: None,
        skipped: json!([]),
        mcp_invocation: None,
        application_jti: None,
    };
    let finish = async {
        while !sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS (SELECT FROM pg_stat_activity WHERE $1 = ANY (pg_blocking_pids(pid)))",
        )
        .bind(holder)
        .fetch_one(&pool)
        .await
        .unwrap()
        {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        released.commit().await.unwrap();
    };
    let (number, ()) = tokio::time::timeout(Duration::from_secs(30), async {
        tokio::join!(record(&pool, &turn), finish)
    })
    .await
    .expect("the turn waits for the other Server");
    assert_eq!(number.unwrap(), Some(2));
}

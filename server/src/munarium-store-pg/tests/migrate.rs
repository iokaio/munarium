// SPDX-License-Identifier: Apache-2.0
//! The update of a 1.6 database, whose last migration is 0103, while it is in
//! use and while two processes want to do it.
use munarium_core::KernelError;
use munarium_store_pg::{migrate, PgStore};
use sqlx::{migrate::Migrator, postgres::PgConnectOptions, ConnectOptions, PgPool};
use std::time::Duration;
use tokio::time::{sleep, timeout};

const RELEASED: i64 = 103;

#[tokio::test]
async fn an_update_lets_requests_pass_and_only_the_command_or_a_server_starts_it() {
    let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
        eprintln!("SKIPPED: MUNARIUM_TEST_DATABASE_URL is unset");
        return;
    };
    let admin = PgPool::connect(&url).await.unwrap();
    let name = format!("migrate_{}", uuid::Uuid::new_v4().simple());
    sqlx::query(&format!("CREATE DATABASE {name}"))
        .execute(&admin)
        .await
        .unwrap();
    let options = url.parse::<PgConnectOptions>().unwrap().database(&name);
    let result = tokio::spawn(check(options.to_url_lossy().to_string())).await;
    sqlx::query(&format!("DROP DATABASE {name} WITH (FORCE)"))
        .execute(&admin)
        .await
        .unwrap();
    result.unwrap();
}

async fn check(url: String) {
    let pool = PgPool::connect(&url).await.unwrap();
    let mut released: Migrator = sqlx::migrate!("./migrations");
    released
        .migrations
        .to_mut()
        .retain(|m| m.version <= RELEASED);
    released.run(&pool).await.unwrap();

    let mut conn = pool.acquire().await.unwrap();
    let before = migrate::status(&mut conn).await.unwrap();
    assert!(before.needs_update());
    assert_eq!(before.pending[0], RELEASED + 1);
    let Err(KernelError::InvalidInput(refusal)) = PgStore::connect_current(&url, "lake").await
    else {
        panic!("a command changed the schema of an earlier release");
    };
    assert!(refusal.contains("munarium-server migrate"), "{refusal}");
    assert_eq!(migrate::status(&mut conn).await.unwrap(), before);

    // A report reads the table that the first migration changes.
    let mut report = pool.begin().await.unwrap();
    sqlx::query("SELECT FROM mcp_invocations")
        .execute(&mut *report)
        .await
        .unwrap();
    let start =
        |url: String| tokio::spawn(async move { PgStore::connect(&url, "lake").await.map(drop) });
    let first = start(url.clone());
    timeout(Duration::from_secs(30), async {
        while !sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS (SELECT FROM pg_locks WHERE NOT granted
               AND relation = 'mcp_invocations'::regclass)",
        )
        .fetch_one(&pool)
        .await
        .unwrap()
        {
            sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the migration waits for the report");
    // The limit of its role is for tables. It waits for the first one longer.
    let limited = Duration::from_millis(100);
    let separator = if url.contains('?') { '&' } else { '?' };
    let second = start(format!(
        "{url}{separator}options=-c%20lock_timeout%3D{}",
        limited.as_millis()
    ));
    timeout(
        migrate::LOCK_WAIT + Duration::from_secs(10),
        sqlx::query("SELECT FROM mcp_invocations").execute(&pool),
    )
    .await
    .expect("a request waits for the report")
    .unwrap();
    assert!(!migrate::complete(&mut conn).await.unwrap());
    sleep(limited * 10).await;
    report.commit().await.unwrap();
    for server in [first, second] {
        server.await.unwrap().unwrap();
    }

    assert!(migrate::complete(&mut conn).await.unwrap());
    PgStore::connect_current(&url, "lake").await.unwrap();
    for table in before.tables {
        let exists: bool = sqlx::query_scalar("SELECT to_regclass($1) IS NOT NULL")
            .bind(table.table)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert!(exists, "{table:?}");
    }
}

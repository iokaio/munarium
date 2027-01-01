// SPDX-License-Identifier: Apache-2.0
//! The refill of the minute quota in one statement (migration 0159), on a
//! database that held policies before it. The clock is a row of the test.

use munarium_store_pg::quota::{lock, refill, Held, Refill};
use sqlx::{migrate::Migrator, postgres::PgConnectOptions, PgPool};
use std::time::Duration;

#[tokio::test]
async fn a_refill_draws_for_both_subjects_or_none_and_decides_after_its_wait() {
    let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
        eprintln!("SKIPPED: MUNARIUM_TEST_DATABASE_URL is unset");
        return;
    };
    let admin = PgPool::connect(&url).await.unwrap();
    let name = format!("refill_{}", uuid::Uuid::new_v4().simple());
    sqlx::query(&format!("CREATE DATABASE {name}"))
        .execute(&admin)
        .await
        .unwrap();
    let options = url.parse::<PgConnectOptions>().unwrap().database(&name);
    let tasks = tokio::task::LocalSet::new();
    let result = tasks
        .run_until(async { tokio::task::spawn_local(check(options)).await })
        .await;
    sqlx::query(&format!("DROP DATABASE {name} WITH (FORCE)"))
        .execute(&admin)
        .await
        .unwrap();
    result.unwrap();
}

fn row(app: &str, revision: i64, minute: i64, granted: i64, refused: bool) -> Refill {
    Refill {
        application_id: app.into(),
        revision,
        minute,
        seconds: minute * 60,
        granted,
        refused,
    }
}

async fn counts(pool: &PgPool) -> Vec<(i64, i64, i64)> {
    sqlx::query_as(
        "SELECT window_id,issued,grants FROM quota_policies
         WHERE tenant_id='lake' AND quota='requests_per_minute' ORDER BY application_id",
    )
    .fetch_all(pool)
    .await
    .unwrap()
}

/// Start a refill while another transaction has the lock, run `change` in
/// that transaction when the refill waits, then commit.
async fn behind(pool: &PgPool, held: Option<Held>, change: &str) -> Vec<Refill> {
    let mut first = pool.begin().await.unwrap();
    lock(&mut first, "lake").await.unwrap();
    let mut second = pool.acquire().await.unwrap();
    let waiter =
        tokio::spawn(async move { refill(&mut second, "lake", "", held, held).await.unwrap() });
    tokio::time::timeout(Duration::from_secs(10), async {
        while !sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS (SELECT FROM pg_locks WHERE locktype='advisory' AND NOT granted
             AND database=(SELECT oid FROM pg_database WHERE datname=current_database()))",
        )
        .fetch_one(pool)
        .await
        .unwrap()
        {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the refill waits for the lock");
    sqlx::raw_sql(change).execute(&mut *first).await.unwrap();
    first.commit().await.unwrap();
    waiter.await.unwrap()
}

async fn check(options: PgConnectOptions) {
    let pool = PgPool::connect_with(options).await.unwrap();
    let all: Migrator = sqlx::migrate!("./migrations");
    let mut before: Migrator = sqlx::migrate!("./migrations");
    before.migrations.to_mut().retain(|m| m.version < 159);
    before.run(&pool).await.unwrap();
    sqlx::raw_sql(
        "INSERT INTO quota_policies(tenant_id,application_id,quota,ceiling,revision,window_id,issued,grants)
         VALUES ('lake','','requests_per_minute',60,1,99,60,20),
                ('lake','reader','requests_per_minute',4,1,100,2,1),
                ('lake','','stored_bytes',1,1,0,0,0),
                ('river','','requests_per_minute',1,1,0,0,0)",
    )
    .execute(&pool)
    .await
    .unwrap();
    all.run(&pool).await.unwrap();
    assert_eq!(counts(&pool).await, [(99, 60, 20), (100, 2, 1)]);
    sqlx::raw_sql(
        "CREATE SCHEMA test_clock;
         CREATE TABLE test_clock.now AS SELECT 6000::bigint AS at;
         CREATE FUNCTION test_clock.clock_timestamp() RETURNS timestamptz LANGUAGE sql VOLATILE
          AS 'SELECT to_timestamp(at) FROM test_clock.now';
         ALTER FUNCTION quota_draw SET search_path=test_clock,public,pg_catalog;",
    )
    .execute(&pool)
    .await
    .unwrap();
    let held = |minute, revision, left| {
        Some(Held {
            minute,
            revision,
            left,
        })
    };
    let mut db = pool.acquire().await.unwrap();

    // One sixteenth of 60 is 3. A held balance counts only if it is current.
    let rows = refill(&mut db, "lake", "reader", held(99, 1, 5), held(100, 1, 1)).await;
    assert_eq!(
        rows.unwrap(),
        [row("", 1, 100, 3, false), row("reader", 1, 100, 0, false)]
    );
    let rows = refill(&mut db, "lake", "reader", held(100, 1, 1), None).await;
    assert_eq!(
        rows.unwrap(),
        [row("", 1, 100, 0, false), row("reader", 1, 100, 2, false)]
    );
    assert_eq!(counts(&pool).await, [(100, 3, 1), (100, 4, 2)]);

    // The application is at its ceiling: nothing is issued for the tenant.
    let rows = refill(&mut db, "lake", "reader", None, None).await;
    assert_eq!(rows.unwrap(), [row("reader", 1, 100, 0, true)]);
    assert_eq!(counts(&pool).await, [(100, 3, 1), (100, 4, 2)]);

    let rows = behind(
        &pool,
        held(100, 1, 5),
        "UPDATE quota_policies SET ceiling=960,revision=2
         WHERE tenant_id='lake' AND application_id='' AND quota='requests_per_minute'",
    )
    .await;
    assert_eq!(rows, [row("", 2, 100, 8, false)]);
    assert_eq!(counts(&pool).await[0], (100, 11, 2));

    let rows = behind(&pool, None, "UPDATE test_clock.now SET at=6060").await;
    assert_eq!(rows, [row("", 2, 101, 8, false)]);
    assert_eq!(counts(&pool).await[0], (101, 8, 1));

    // Large blocks shrink at the end and add up to the limit exactly.
    sqlx::raw_sql(
        "UPDATE quota_policies SET ceiling=180000,revision=3
         WHERE tenant_id='lake' AND application_id='' AND quota='requests_per_minute';
         UPDATE test_clock.now SET at=6120",
    )
    .execute(&pool)
    .await
    .unwrap();
    let (mut blocks, mut issued) = (Vec::new(), 0);
    loop {
        let rows = refill(&mut db, "lake", "", None, None).await.unwrap();
        if rows[0].refused {
            break;
        }
        issued += rows[0].granted;
        blocks.push(rows[0].granted);
    }
    assert_eq!((blocks[0], blocks[blocks.len() - 2]), (300, 8));
    assert!(blocks.is_sorted_by(|a, b| a >= b));
    assert!(blocks.len() < 800, "{}", blocks.len());
    assert_eq!(issued, 180_000);

    let rows = behind(
        &pool,
        None,
        "UPDATE quota_policies SET ceiling=NULL,revision=4 WHERE tenant_id='lake'",
    )
    .await;
    assert_eq!(rows, []);
}

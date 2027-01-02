// SPDX-License-Identifier: Apache-2.0
//! The update of a 1.6 database, whose last migration is 0103, while it is in
//! use and while two processes want to do it.
use munarium_core::KernelError;
use munarium_store_pg::{migrate, PgStore};
use sqlx::{migrate::Migrator, postgres::PgConnectOptions, ConnectOptions, Executor, PgPool};
use std::time::Duration;
use tokio::time::{sleep, timeout};

const RELEASED: i64 = 103;

/// The tables that Server 1.6 reads with `SELECT *`. It keeps these statements
/// prepared, and PostgreSQL refuses them when a column is added, removed or changed.
const READ_WHOLE: [&str; 6] = [
    "anchors",
    "claims",
    "digests",
    "promises",
    "source_retention",
    "token_budget_reservations",
];

#[tokio::test]
async fn an_update_lets_requests_pass_and_only_the_command_or_a_server_starts_it() {
    with_database(check).await;
}

#[tokio::test]
async fn large_history_requires_preparation_or_explicit_consent_before_0104() {
    with_database(|url| history(url, false)).await;
    with_database(|url| history(url, true)).await;
}

async fn with_database<F: std::future::Future<Output = ()> + Send + 'static>(
    test: impl FnOnce(String) -> F,
) {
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
    let result = tokio::spawn(test(options.to_url_lossy().to_string())).await;
    sqlx::query(&format!("DROP DATABASE {name} WITH (FORCE)"))
        .execute(&admin)
        .await
        .unwrap();
    result.unwrap();
}

async fn released_database(url: &str) -> PgPool {
    let pool = PgPool::connect(url).await.unwrap();
    let mut released: Migrator = sqlx::migrate!("./migrations");
    released
        .migrations
        .to_mut()
        .retain(|m| m.version <= RELEASED);
    released.run(&pool).await.unwrap();
    pool
}

async fn history(url: String, allow: bool) {
    let pool = released_database(&url).await;
    let mut conn = pool.acquire().await.unwrap();
    conn.execute(
        "SET effective_cache_size='8kB';
         INSERT INTO interactions(tenant_id,id,uid,plane,method,created_at)
         SELECT 'lake', n::text, 'reader', 'rest', 'GET', now() - interval '1 day'
           FROM generate_series(1,1000) n",
    )
    .await
    .unwrap();
    let before = migrate::status(&mut conn).await.unwrap();
    assert_eq!(before.pending[0], RELEASED + 1);
    let refuse = async |conn: &mut sqlx::PgConnection| {
        let Err(KernelError::InvalidInput(reason)) = migrate::run(conn, None, false).await else {
            panic!("large history was not refused");
        };
        assert_eq!(before.refusal.as_ref(), Some(&reason));
        for text in [
            "0142",
            "interactions",
            "bytes",
            "interactions_range_key",
            "prior_end",
            "migrate --unprepared",
        ] {
            assert!(reason.contains(text), "{reason}");
        }
        assert_eq!(migrate::status(conn).await.unwrap(), before);
    };
    refuse(&mut conn).await;
    let separator = if url.contains('?') { '&' } else { '?' };
    let startup = format!("{url}{separator}options=-c%20effective_cache_size%3D8kB");
    let Err(KernelError::InvalidInput(reason)) = PgStore::connect(&startup, "lake").await else {
        panic!("automatic startup must respect the same refusal");
    };
    assert_eq!(before.refusal.as_ref(), Some(&reason));
    assert_eq!(migrate::status(&mut conn).await.unwrap(), before);
    if !allow {
        sqlx::query("CREATE UNIQUE INDEX CONCURRENTLY interactions_range_key ON interactions(tenant_id,id,created_at)")
            .execute(&mut *conn).await.unwrap();
        conn.execute(
            "DO $$ BEGIN EXECUTE format('ALTER TABLE interactions ADD CONSTRAINT prior_end
             CHECK(created_at < %L::timestamptz)', now() - interval '1 hour'); END $$",
        )
        .await
        .unwrap();
        refuse(&mut conn).await;
        conn.execute(
            "ALTER TABLE interactions DROP CONSTRAINT prior_end;
             DO $$ BEGIN EXECUTE format('ALTER TABLE interactions ADD CONSTRAINT prior_end
             CHECK(created_at < %L::timestamptz) NOT VALID', now() + interval '1 day'); END $$",
        )
        .await
        .unwrap();
        refuse(&mut conn).await;
        sqlx::query("ALTER TABLE interactions VALIDATE CONSTRAINT prior_end")
            .execute(&mut *conn)
            .await
            .unwrap();
        // A concurrent build registers the index before waiting for writers.
        conn.execute("DROP INDEX interactions_range_key; SET lock_timeout='200ms'")
            .await
            .unwrap();
        let mut writer = pool.begin().await.unwrap();
        sqlx::query("LOCK TABLE interactions IN ROW EXCLUSIVE MODE")
            .execute(&mut *writer)
            .await
            .unwrap();
        let interrupted = sqlx::query("CREATE UNIQUE INDEX CONCURRENTLY interactions_range_key ON interactions(tenant_id,id,created_at)")
            .execute(&mut *conn).await.unwrap_err();
        writer.rollback().await.unwrap();
        sqlx::query("RESET lock_timeout")
            .execute(&mut *conn)
            .await
            .unwrap();
        assert_eq!(
            interrupted.as_database_error().unwrap().code().as_deref(),
            Some("55P03")
        );
        let valid: bool = sqlx::query_scalar(
            "SELECT indisvalid FROM pg_index WHERE indexrelid='interactions_range_key'::regclass",
        )
        .fetch_one(&mut *conn)
        .await
        .unwrap();
        assert!(!valid);
        refuse(&mut conn).await;
        sqlx::query("REINDEX INDEX interactions_range_key")
            .execute(&mut *conn)
            .await
            .unwrap();

        // A validated bound alone must not let a different index pass.
        for key in [r#"tenant_id COLLATE "C""#, "tenant_id text_pattern_ops"] {
            sqlx::query("ALTER INDEX interactions_range_key RENAME TO held_key")
                .execute(&mut *conn)
                .await
                .unwrap();
            sqlx::query(&format!(
                "CREATE UNIQUE INDEX interactions_range_key ON interactions ({key}, id, created_at)"
            ))
            .execute(&mut *conn)
            .await
            .unwrap();
            refuse(&mut conn).await;
            conn.execute("DROP INDEX interactions_range_key; ALTER INDEX held_key RENAME TO interactions_range_key").await.unwrap();
        }
    }
    let status = migrate::status(&mut conn).await.unwrap();
    assert_eq!(status.refusal.is_some(), allow);
    let table = status
        .tables
        .iter()
        .find(|table| table.migration == 142)
        .unwrap();
    assert_eq!(table.prepared, !allow);
    migrate::run(&mut conn, None, allow).await.unwrap();
    assert!(migrate::complete(&mut conn).await.unwrap());
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM interactions_prior")
        .fetch_one(&mut *conn)
        .await
        .unwrap();
    assert_eq!(rows, 1000);
}

async fn check(url: String) {
    let pool = released_database(&url).await;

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

    let mut old_server = pool.acquire().await.unwrap();
    for table in READ_WHOLE {
        sqlx::query(&format!("SELECT * FROM {table}"))
            .execute(&mut *old_server)
            .await
            .unwrap();
    }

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
    for table in READ_WHOLE {
        sqlx::query(&format!("SELECT * FROM {table}"))
            .execute(&mut *old_server)
            .await
            .unwrap_or_else(|e| panic!("a running 1.6 Server cannot read {table}: {e}"));
    }
    for table in before.tables {
        let exists: bool = sqlx::query_scalar("SELECT to_regclass($1) IS NOT NULL")
            .bind(table.table)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert!(exists, "{table:?}");
    }
}

#[tokio::test]
async fn the_retention_lock_of_0181_keeps_a_recorded_denial() {
    with_database(retention_lock).await;
}

async fn retention_lock(url: String) {
    let pool = released_database(&url).await;
    for statement in [
        "INSERT INTO sources (tenant_id,source_id,filename,content_hash,media_type,blob_uri,storage_backend,bytes_len)
         VALUES ('lake','kept','kept','h','text/plain','u','pg',1), ('lake','gone','gone','h','text/plain','u','pg',1)",
        "INSERT INTO source_retention (tenant_id,source_id,path,denied) VALUES ('lake','gone','gone',true)",
    ] {
        pool.execute(statement).await.unwrap();
    }
    let mut conn = pool.acquire().await.unwrap();
    migrate::run(&mut conn, None, false).await.unwrap();
    pool.execute("UPDATE sources SET extraction_status='ok' WHERE source_id='kept'")
        .await
        .unwrap();
    let refused = pool
        .execute("UPDATE sources SET extraction_status='ok' WHERE source_id='gone'")
        .await
        .unwrap_err();
    assert!(refused.to_string().contains("denied by retention policy"));
}

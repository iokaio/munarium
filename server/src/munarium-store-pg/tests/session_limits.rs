// SPDX-License-Identifier: Apache-2.0
//! What PostgreSQL keeps of a client that vanished, and for how long.
use munarium_store_pg::{fleet, session, upkeep, PgStore};
use sqlx::{Connection, PgConnection, PgPool};
use std::time::Duration;
use tokio::time::{sleep, timeout, Instant};

#[path = "../../../tests/support/relay.rs"]
mod relay;
use relay::{with_settings as with, Relay};

/// The limit is 60 s. The rest is for a slow computer.
const FREED: Duration = Duration::from_secs(90);

fn database() -> Option<String> {
    let url = std::env::var("MUNARIUM_TEST_DATABASE_URL").ok();
    if url.is_none() {
        eprintln!("UNAVAILABLE: requires a disposable MUNARIUM_TEST_DATABASE_URL");
    }
    url
}

async fn setting(conn: &mut PgConnection, name: &str) -> i64 {
    sqlx::query_scalar("SELECT setting::bigint FROM pg_settings WHERE name=$1")
        .bind(name)
        .fetch_one(conn)
        .await
        .unwrap()
}

#[tokio::test]
async fn a_vanished_client_gives_its_transaction_locks_back() {
    let Some(url) = database() else { return };
    let store = PgStore::connect(&url, "session-limits").await.unwrap();
    let relay = Relay::start(&url, "pg_advisory").await;
    let client = PgStore::connect(&relay.url(&[]), "session-limits")
        .await
        .unwrap();
    let key = uuid::Uuid::new_v4().to_string();
    const LOCK: &str = "SELECT pg_advisory_xact_lock(hashtextextended($1, 0))";
    let mut tx = client.pool().begin().await.unwrap();
    sqlx::query(LOCK)
        .bind(&key)
        .execute(&mut *tx)
        .await
        .unwrap();
    relay.silence(false);
    drop(tx);
    drop(client);
    let mut next = store.pool().begin().await.unwrap();
    timeout(FREED, sqlx::query(LOCK).bind(&key).execute(&mut *next))
        .await
        .expect("the vanished client still has its lock")
        .unwrap();
}

#[tokio::test]
async fn the_shorter_limit_applies_wherever_the_operator_sets_it() {
    const TRANSACTION: &str = "idle_in_transaction_session_timeout";
    let Some(url) = database() else { return };
    for (own, expected) in [
        (None, 60000),
        (Some(0), 60000),
        (Some(700), 700),
        (Some(900000), 60000),
    ] {
        let own = own.map(|value: i64| format!("{TRANSACTION}={value}"));
        let url = with(&url, &own.iter().map(String::as_str).collect::<Vec<_>>());
        let store = PgStore::connect(&url, "session-limits").await.unwrap();
        let mut conn = store.pool().acquire().await.unwrap();
        assert_eq!(setting(&mut conn, TRANSACTION).await, expected, "{own:?}");
        // The migration's own limit does not stay on the connection.
        assert_eq!(setting(&mut conn, "idle_session_timeout").await, 0);
        // Work outside PostgreSQL may last longer, but not past the
        // operator's own limit.
        let own = own.map_or(0, |own| own.split('=').nth(1).unwrap().parse().unwrap());
        for limit in [None, Some(300000)] {
            let allowed = match (own, limit) {
                (0, limit) => limit.unwrap_or(0),
                (own, limit) => own.min(limit.unwrap_or(own)),
            };
            let mut tx = conn.begin().await.unwrap();
            session::allow_idle(&mut tx, limit.map(|ms| Duration::from_millis(ms as u64)))
                .await
                .unwrap();
            assert_eq!(
                setting(&mut tx, TRANSACTION).await,
                allowed,
                "{own} {limit:?}"
            );
            tx.commit().await.unwrap();
            assert_eq!(setting(&mut conn, TRANSACTION).await, expected);
        }
    }

    // A limit of the database or the role counts as well.
    let (name, admin) = create_database(&url).await;
    sqlx::query(&format!("ALTER DATABASE {name} SET {TRANSACTION} = 800"))
        .execute(&admin)
        .await
        .unwrap();
    let store = PgStore::connect(&database_url(&url, &name), "session-limits")
        .await
        .unwrap();
    let mut conn = store.pool().acquire().await.unwrap();
    assert_eq!(setting(&mut conn, TRANSACTION).await, 800);
    drop(conn);
    drop_database(&admin, &name, store).await;
}

#[tokio::test]
async fn a_lock_session_reports_the_limit_in_force() {
    let Some(url) = database() else { return };
    for (own, expected) in [(0, 30000), (2000, 2000), (45000, 30000)] {
        let url = with(&url, &[&format!("idle_session_timeout={own}")]);
        let mut conn = PgConnection::connect(&url).await.unwrap();
        let limit = session::limit_idle_session(&mut conn, Duration::from_secs(30))
            .await
            .unwrap();
        assert_eq!(limit, Duration::from_millis(expected));
        assert_eq!(
            setting(&mut conn, "idle_session_timeout").await,
            expected as i64
        );
    }
}

#[tokio::test]
async fn a_transaction_that_was_idle_too_long_fails_and_says_why() {
    let Some(url) = database() else { return };
    let url = with(&url, &["idle_in_transaction_session_timeout=300"]);
    let store = PgStore::connect(&url, "session-limits").await.unwrap();
    for commit in [false, true] {
        let mut tx = store.pool().begin().await.unwrap();
        sqlx::query("SELECT 1").execute(&mut *tx).await.unwrap();
        sleep(Duration::from_secs(1)).await;
        let error = if commit {
            tx.commit().await.unwrap_err()
        } else {
            sqlx::query("SELECT 1").execute(&mut *tx).await.unwrap_err()
        };
        assert!(
            error.to_string().contains("idle-in-transaction timeout"),
            "{error:?}"
        );
    }
    // The pool replaces the connection.
    sqlx::query("SELECT 1").execute(store.pool()).await.unwrap();
}

#[tokio::test]
async fn a_start_waits_for_a_long_migration() {
    let Some(url) = database() else { return };
    let (name, admin) = create_database(&url).await;
    let own = database_url(&url, &name);
    let mut running = PgConnection::connect(&own).await.unwrap();
    use sqlx::migrate::Migrate;
    running.lock().await.unwrap();
    // Both limits are shorter than the wait.
    let limited = with(
        &own,
        &[
            "idle_session_timeout=1s",
            "idle_in_transaction_session_timeout=1s",
        ],
    );
    let start = tokio::spawn(async move { PgStore::connect(&limited, "session-limits").await });
    for _ in 0..8 {
        sleep(Duration::from_millis(500)).await;
        sqlx::query("SELECT 1").execute(&mut running).await.unwrap();
        assert!(!start.is_finished());
    }
    running.unlock().await.unwrap();
    let store = timeout(FREED, start).await.unwrap().unwrap().unwrap();
    drop_database(&admin, &name, store).await;
}

#[tokio::test]
async fn a_vanished_migration_does_not_stop_the_next_start() {
    let Some(url) = database() else { return };
    let (name, admin) = create_database(&url).await;
    let own = database_url(&url, &name);
    // Silent from the first statement after the migration lock.
    let relay = Relay::start(&own, "pg_advisory_lock").await;
    let first = tokio::spawn({
        let url = relay.url(&[]);
        async move { PgStore::connect(&url, "session-limits").await.map(|_| ()) }
    });
    timeout(FREED, async {
        loop {
            let held: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT FROM pg_locks JOIN pg_database d ON d.oid=database
                                 WHERE datname=$1 AND locktype='advisory' AND granted)",
            )
            .bind(&name)
            .fetch_one(&admin)
            .await
            .unwrap();
            if held {
                break;
            }
        }
    })
    .await
    .unwrap();
    relay.silence(false);
    first.abort();
    assert!(first.await.unwrap_err().is_cancelled());
    let start = Instant::now();
    let store = timeout(FREED, PgStore::connect(&own, "session-limits"))
        .await
        .expect("the vanished client still has the migration lock")
        .unwrap();
    println!("the next start took {:?}", start.elapsed());
    drop_database(&admin, &name, store).await;
}

async fn create_database(url: &str) -> (String, PgPool) {
    let admin = PgPool::connect(url).await.unwrap();
    let name = format!("session_limits_{}", uuid::Uuid::new_v4().simple());
    sqlx::query(&format!("CREATE DATABASE {name}"))
        .execute(&admin)
        .await
        .unwrap();
    (name, admin)
}

fn database_url(url: &str, name: &str) -> String {
    let (server, _) = url.rsplit_once('/').unwrap();
    format!("{server}/{name}")
}

async fn drop_database(admin: &PgPool, name: &str, store: PgStore) {
    store.pool().close().await;
    sqlx::query(&format!("DROP DATABASE {name} WITH (FORCE)"))
        .execute(admin)
        .await
        .unwrap();
}

// The row that a heartbeat writes is held by another transaction, as by the
// heartbeat before it while its commit waits for a lost standby.
#[tokio::test]
async fn a_heartbeat_that_cannot_write_leaves_no_session_waiting() {
    let Some(url) = database() else { return };
    let store = PgStore::connect(&url, "session-limits").await.unwrap();
    let own = upkeep::pool(store.pool());
    let environment = uuid::Uuid::new_v4().to_string();
    let heartbeat = || fleet::Heartbeat {
        environment: environment.clone(),
        replica_id: "one".into(),
        instance_id: "one".into(),
        version: "test".into(),
        plane: "both".into(),
        replica_count: 1,
        capabilities: Vec::new(),
        mcp_generation_policy_sha256: None,
        mcp_tool_sets_file_sha256: None,
        mcp_set_policy_sha256: None,
        seconds: 45,
        document_pool_bytes: None,
        document_worker_bytes: None,
        document_worker_identity: "test".into(),
        document_next_identity: None,
        running_larger_cache: false,
        running_larger_workers: false,
    };
    fleet::beat(&own, heartbeat()).await.unwrap();
    let mut held = store.pool().begin().await.unwrap();
    sqlx::query("SELECT 1 FROM server_replica_heartbeats WHERE environment_id=$1 FOR UPDATE")
        .bind(&environment)
        .execute(&mut *held)
        .await
        .unwrap();
    for _ in 0..3 {
        let error = fleet::beat(&own, heartbeat()).await.unwrap_err();
        assert!(error.to_string().contains("lock timeout"), "{error}");
    }
    let waiting: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM pg_stat_activity
          WHERE datname=current_database() AND wait_event_type='Lock'
            AND query LIKE '%server_replica_heartbeats%' AND pid<>pg_backend_pid()",
    )
    .fetch_one(&mut *held)
    .await
    .unwrap();
    assert_eq!(waiting, 0);
    held.rollback().await.unwrap();
    // The row was live until now, so the failed writes changed nothing.
    assert!(fleet::beat(&own, heartbeat()).await.unwrap());
}

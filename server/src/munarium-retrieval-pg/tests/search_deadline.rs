// SPDX-License-Identifier: Apache-2.0
//! A search statement ends with the deadline of its request, and the limit
//! stays with its transaction.

use std::str::FromStr;
use std::time::{Duration, Instant};

use munarium_core::retrieval::{SearchParams, SearchResult};
use munarium_core::{KernelError, Result};
use munarium_retrieval_pg::semantic::{SemanticQuery, SemanticSpace};
use munarium_retrieval_pg::{CollectionInfo, LocalHashEmbedder, PgRetrieval};
use munarium_store_pg::{search_deadline, PgStore};
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{Connection, PgConnection, PgPool};

const DIMS: usize = 64;
/// The deadline of a search that meets a locked table.
const SHORT: Duration = Duration::from_millis(600);
/// What these tests allow after the deadline for scheduling and the cancel.
const TOLERANCE: Duration = Duration::from_millis(250);

struct Fixture {
    url: String,
    /// One connection, so that what a search leaves on it is seen.
    pool: PgPool,
    pg: PgRetrieval,
    application: String,
    collection: CollectionInfo,
    index: String,
    query: SemanticQuery,
}

impl Fixture {
    async fn new() -> Option<Self> {
        let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
            eprintln!("UNAVAILABLE: requires MUNARIUM_TEST_DATABASE_URL");
            return None;
        };
        let tenant = format!("search-deadline-{}", uuid::Uuid::new_v4().simple());
        let setup = PgStore::connect(&url, &tenant).await.unwrap();
        let pg = PgRetrieval::new(setup.pool().clone(), &tenant);
        let info = pg
            .ensure_collection("deadline", "shape@1", 0, &[], None)
            .await
            .unwrap();
        let collection = info.id.clone();
        let (source, _, _) = pg
            .put_source("", "text/markdown", "a.md", None, b"A fictional planet.")
            .await
            .unwrap();
        pg.bind_source(&collection, &source, None).await.unwrap();
        let space =
            SemanticSpace::from_descriptor(serde_json::json!({"model": "fixture"}), DIMS).unwrap();
        let index = pg
            .build_semantic_index(&collection, 500, 1, &space)
            .await
            .unwrap()
            .id;
        let mut vector = vec![0.0; DIMS];
        vector[0] = 1.0;
        let rows: Vec<(String, Vec<f32>)> = pg
            .semantic_chunks_pending(&collection, &index, 10)
            .await
            .unwrap()
            .into_iter()
            .map(|(chunk, _)| (chunk, vector.clone()))
            .collect();
        pg.write_semantic_vectors(&collection, &index, &rows, None)
            .await
            .unwrap();
        pg.activate_collection_index(&collection, &index)
            .await
            .unwrap();

        let application = tenant.clone();
        let options = PgConnectOptions::from_str(&url)
            .unwrap()
            .application_name(&application);
        let pool = PgPoolOptions::new()
            .max_connections(1)
            .connect_with(options)
            .await
            .unwrap();
        Some(Self {
            url,
            pg: PgRetrieval::new(pool.clone(), &tenant),
            pool,
            application,
            collection: info,
            index,
            query: SemanticQuery {
                vector,
                fingerprint: space.fingerprint(),
            },
        })
    }

    async fn search(&self, learned: bool) -> Result<SearchResult> {
        let prepared =
            PgRetrieval::prepare_query("planet", &SearchParams::default(), &LocalHashEmbedder);
        let query = learned.then_some(&self.query);
        self.pg
            .search_restricted(&self.collection.id, &prepared, &self.index, query, None)
            .await
    }

    /// A second session that holds `table` in this lock mode until it ends.
    async fn hold(&self, table: &str, mode: &str) -> PgConnection {
        let mut holder = PgConnection::connect(&self.url).await.unwrap();
        sqlx::raw_sql(&format!("BEGIN; LOCK TABLE {table} IN {mode} MODE"))
            .execute(&mut holder)
            .await
            .unwrap();
        holder
    }

    /// The statements of the search's sessions that PostgreSQL runs now.
    async fn running(&self, observer: &mut PgConnection) -> i64 {
        sqlx::query_scalar(
            "SELECT count(*) FROM pg_stat_activity
              WHERE application_name = $1 AND state = 'active'",
        )
        .bind(&self.application)
        .fetch_one(observer)
        .await
        .unwrap()
    }

    /// The backend of the one connection, and the limit that it has now.
    async fn session(&self) -> (i32, String) {
        sqlx::query_as("SELECT pg_backend_pid(), current_setting('statement_timeout')")
            .fetch_one(&self.pool)
            .await
            .unwrap()
    }
}

#[tokio::test]
async fn a_search_statement_ends_with_the_deadline_of_its_request() {
    let Some(f) = Fixture::new().await else {
        return;
    };
    let before = f.session().await;
    let within = |learned| {
        search_deadline::within(Instant::now() + Duration::from_secs(30), f.search(learned))
    };
    assert!(!within(false).await.unwrap().hits.is_empty());
    assert!(!within(true).await.unwrap().hits.is_empty());
    assert_eq!(f.session().await, before);
    // A longer time than `statement_timeout` takes.
    let years = Duration::from_secs(60 * 60 * 24 * 365);
    search_deadline::within(Instant::now() + years, f.search(false))
        .await
        .unwrap();

    // A later statement of a transaction gets the time that is left then.
    search_deadline::within(Instant::now() + Duration::from_secs(30), async {
        let since = Instant::now();
        let mut tx = search_deadline::begin(&f.pool).await.unwrap();
        let first: String = sqlx::query_scalar("SELECT current_setting('statement_timeout')")
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
        search_deadline::again(&mut tx, since).await.unwrap();
        let later: String = sqlx::query_scalar("SELECT current_setting('statement_timeout')")
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        assert!(later < first, "{first} then {later}");
    })
    .await;

    let mut observer = PgConnection::connect(&f.url).await.unwrap();
    for (table, learned) in [
        ("collection_chunks", false),
        ("semantic_chunk_vectors_any", true),
    ] {
        let holder = f.hold(table, "ACCESS EXCLUSIVE").await;
        let started = Instant::now();
        let search = async {
            let result = search_deadline::within(started + SHORT, f.search(learned)).await;
            (result, started.elapsed())
        };
        // The lock is held all the time: only the limit can end the statement.
        let observe = async {
            tokio::time::sleep_until((started + SHORT / 2).into()).await;
            let waiting = f.running(&mut observer).await;
            tokio::time::sleep_until((started + SHORT + TOLERANCE).into()).await;
            (waiting, f.running(&mut observer).await)
        };
        let ((result, took), (waiting, left)) =
            tokio::time::timeout(Duration::from_secs(20), async {
                tokio::join!(search, observe)
            })
            .await
            .expect("the statement ends although the lock is still held");
        let error = result.expect_err("a search that cannot read is no result");
        assert!(search_deadline::is_refused(&error), "{table}: {error}");
        assert!(
            took >= SHORT && took < SHORT + TOLERANCE,
            "{table}: {took:?}"
        );
        assert_eq!(waiting, 1, "{table}: the statement did not wait");
        assert_eq!(left, 0, "{table}: a statement ran after the deadline");
        drop(holder);
        assert_eq!(f.session().await, before, "{table}: a limit stayed");
    }

    // No time left: no statement is sent.
    let none = search_deadline::within(Instant::now(), f.search(false)).await;
    assert!(search_deadline::is_refused(&none.unwrap_err()));

    // A shorter limit of the role stays in force, and is not the deadline.
    sqlx::query("SET statement_timeout = '300ms'")
        .execute(&f.pool)
        .await
        .unwrap();
    let holder = f.hold("collection_chunks", "ACCESS EXCLUSIVE").await;
    let started = Instant::now();
    let error = tokio::time::timeout(
        Duration::from_secs(20),
        search_deadline::within(started + Duration::from_secs(10), f.search(false)),
    )
    .await
    .expect("the limit of the role ends the statement")
    .unwrap_err();
    assert!(matches!(error, KernelError::Storage(_)), "{error}");
    assert!(started.elapsed() < Duration::from_secs(5));
    assert_eq!(f.running(&mut observer).await, 0);
    drop(holder);
    assert_eq!(f.session().await, (before.0, "300ms".to_string()));
}

/// An index of an older release has no number forms. The first search fills
/// them in a task of its own, and waits for it no longer than its time.
#[tokio::test]
async fn a_search_does_not_wait_past_its_deadline_for_old_statistics() {
    let Some(f) = Fixture::new().await else {
        return;
    };
    sqlx::query("DELETE FROM index_number_lexemes WHERE index_version_id = $1")
        .bind(&f.index)
        .execute(&f.pool)
        .await
        .unwrap();
    let collections = [f.collection.clone()];
    let digits = ["4436097".to_string()];
    // Reads go on, the insert of the fill waits.
    let holder = f.hold("index_number_lexemes", "EXCLUSIVE").await;
    let started = Instant::now();
    let error = tokio::time::timeout(
        Duration::from_secs(20),
        search_deadline::within(
            started + SHORT,
            f.pg.number_form_lexemes(&collections, &digits),
        ),
    )
    .await
    .expect("the search does not wait for the fill")
    .unwrap_err();
    assert!(search_deadline::is_refused(&error), "{error}");
    assert!(started.elapsed() < SHORT + TOLERANCE);

    // Released, the same fill finishes, and a later search finds its rows.
    drop(holder);
    let filled: i64 = tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            let rows: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM index_number_lexemes
                  WHERE index_version_id = $1 AND digits = ''",
            )
            .bind(&f.index)
            .fetch_one(&f.pool)
            .await
            .unwrap();
            if rows > 0 {
                break rows;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the fill finishes");
    assert_eq!(filled, 1);
}

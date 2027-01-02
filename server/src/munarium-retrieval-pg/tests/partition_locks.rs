// SPDX-License-Identifier: Apache-2.0
//! Check actual relation locks, including planning work that EXPLAIN omits.
use munarium_retrieval_pg::PgRetrieval;
use munarium_store_pg::PgStore;
use sqlx::postgres::PgPoolOptions;

#[tokio::test]
async fn only_the_requested_collection_is_locked_even_on_the_sixth_call() {
    let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
        eprintln!("SKIPPED: MUNARIUM_TEST_DATABASE_URL is unset");
        return;
    };
    let tenant = format!("locks-{}", uuid::Uuid::new_v4());
    let store = PgStore::connect(&url, &tenant).await.unwrap();
    let setup = PgRetrieval::new(store.pool().clone(), &tenant);
    let col = setup
        .ensure_collection("wanted", "shape@1", 0, &[], None)
        .await
        .unwrap()
        .id;
    setup
        .ensure_collection("unrelated", "shape@1", 0, &[], None)
        .await
        .unwrap();
    let (source, _, _) = setup
        .put_source("", "text/plain", "one.txt", None, b"one searchable passage")
        .await
        .unwrap();
    setup.bind_source(&col, &source, None).await.unwrap();
    let version = setup
        .build_collection_index(&col, 500, 1, true)
        .await
        .unwrap()
        .id;
    let filter = setup
        .source_filter(&col, &version, &[], &[], None, None)
        .await
        .unwrap();

    // The public methods check out a connection themselves. Keep their reads
    // in one backend and inspect its locks before each transaction ends.
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .connect(&url)
        .await
        .unwrap();
    let r = PgRetrieval::new(pool.clone(), &tenant);
    let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&pool)
        .await
        .unwrap();
    let mut observed = Vec::new();
    for _ in 1..=7 {
        sqlx::query("BEGIN").execute(&pool).await.unwrap();
        let verified = r.verify_collection_index(&version).await.unwrap();
        assert_eq!(verified["chunks"], 1);
        let ids = r.matching_sources(&col, &version, &filter).await.unwrap();
        assert_eq!(ids.as_slice(), std::slice::from_ref(&source));
        let legacy: Vec<String> = sqlx::query_scalar("SELECT matching_index_sources($1,$2,$3,$4)")
            .bind(&tenant)
            .bind(&col)
            .bind(&version)
            .bind(serde_json::json!({"legacy": true}))
            .fetch_all(&pool)
            .await
            .unwrap();
        assert_eq!(legacy, ids);
        r.export_collection_chunks(&col, &version, |_| Ok(()))
            .await
            .unwrap();
        let (backend, partitions, indexes): (i32, i64, i64) = sqlx::query_as(
            "WITH leaves AS (SELECT inhrelid FROM pg_inherits WHERE inhparent='collection_chunks'::regclass)
             SELECT pg_backend_pid(),
                    count(DISTINCT relation) FILTER (WHERE relation IN (SELECT inhrelid FROM leaves)),
                    count(DISTINCT relation) FILTER (WHERE relation IN
                      (SELECT indexrelid FROM pg_index JOIN leaves ON indrelid=inhrelid))
             FROM pg_locks WHERE pid=pg_backend_pid() AND granted",
        ).fetch_one(&pool).await.unwrap();
        sqlx::query("ROLLBACK").execute(&pool).await.unwrap();
        assert_eq!(backend, pid);
        observed.push((partitions, indexes));
    }
    // The number of indexes can change. Count the ones on this leaf.
    let expected: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM pg_index WHERE indrelid=(
           SELECT tableoid FROM collection_chunks WHERE tenant_id=$1 AND collection_id=$2 LIMIT 1)",
    )
    .persistent(false)
    .bind(&tenant)
    .bind(&col)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(expected > 0);
    assert_eq!(observed, vec![(1, expected); 7]);
}

// A plan can lock an unrelated leaf even when it returns the right rows.
// Hold just that leaf on another connection. Reuse a single backend for
// each series so that a cached query reaches the generic-plan decision.
#[tokio::test]
async fn repeated_search_and_maintenance_ignore_an_unrelated_locked_partition() {
    use munarium_retrieval_pg::{
        semantic::{SemanticQuery, SemanticSpace, SEMANTIC_DIMS},
        LocalHashEmbedder,
    };
    let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
        eprintln!("SKIPPED: MUNARIUM_TEST_DATABASE_URL is unset");
        return;
    };
    let tenant = format!("search-locks-{}", uuid::Uuid::new_v4());
    let store = PgStore::connect(&url, &tenant).await.unwrap();
    let setup = PgRetrieval::new(store.pool().clone(), &tenant);
    let (source, _, _) = setup
        .put_source("", "text/plain", "one.txt", None, b"one searchable passage")
        .await
        .unwrap();
    let mut versions = Vec::new();
    for name in ["wanted", "unrelated"] {
        let id = setup
            .ensure_collection(name, "shape@1", 0, &[], None)
            .await
            .unwrap()
            .id;
        setup.bind_source(&id, &source, None).await.unwrap();
        let index = setup
            .build_collection_index(&id, 500, 1, true)
            .await
            .unwrap();
        versions.push((id, index.id));
    }
    let (col, version) = &versions[0];
    let space =
        SemanticSpace::from_descriptor(serde_json::json!({"model":"fixture"}), SEMANTIC_DIMS)
            .unwrap();
    let sem = setup
        .build_semantic_index(col, 500, 1, &space)
        .await
        .unwrap()
        .id;
    let vector = vec![1.0; SEMANTIC_DIMS];
    let pending = setup.semantic_chunks_pending(col, &sem, 1).await.unwrap();
    setup
        .write_semantic_vectors(col, &sem, &[(pending[0].0.clone(), vector.clone())], None)
        .await
        .unwrap();
    let query = SemanticQuery {
        vector,
        fingerprint: space.fingerprint(),
    };
    let prepared =
        PgRetrieval::prepare_query("searchable", &Default::default(), &LocalHashEmbedder);
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .connect(&url)
        .await
        .unwrap();
    sqlx::query("SET lock_timeout = '1s'")
        .execute(&pool)
        .await
        .unwrap();
    let r = PgRetrieval::new(pool.clone(), &tenant);
    let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&pool)
        .await
        .unwrap();
    // regclass renders a quoted identifier for the relation that owns this row.
    let leaf: String = sqlx::query_scalar(
        "SELECT tableoid::regclass::text FROM collection_chunks WHERE tenant_id=$1 AND collection_id=$2 LIMIT 1"
    ).persistent(false).bind(&tenant).bind(&versions[1].0).fetch_one(store.pool()).await.unwrap();
    let mut blocker = store.pool().begin().await.unwrap();
    sqlx::query(&format!("LOCK TABLE ONLY {leaf} IN ACCESS EXCLUSIVE MODE"))
        .execute(&mut *blocker)
        .await
        .unwrap();

    for round in 1..=7 {
        let found = r
            .search_restricted(col, &prepared, version, None, None)
            .await
            .unwrap_or_else(|err| panic!("unfiltered search round {round}: {err}"));
        assert_eq!(found.hits.len(), 1);
    }
    let prefixes = vec!["one".to_string()];
    let captured = r
        .source_filter(col, version, &prefixes, &[], None, None)
        .await
        .unwrap();
    for _ in 1..=7 {
        assert_eq!(
            r.search_restricted(col, &prepared, version, None, Some(&captured))
                .await
                .unwrap()
                .hits
                .len(),
            1
        );
        assert_eq!(
            r.search_restricted(col, &prepared, &sem, Some(&query), None)
                .await
                .unwrap()
                .hits
                .len(),
            1
        );
        assert!(r
            .semantic_chunks_pending(col, &sem, 1)
            .await
            .unwrap()
            .is_empty());
        assert!(r.semantic_coverage(col, &sem).await.unwrap().complete());
        r.version_facts(version).await.unwrap();
        r.exported_sources(col, version).await.unwrap();
        r.pinned_source_hashes(version, Some(col), std::slice::from_ref(&source))
            .await
            .unwrap();
        r.record_lexeme_frequency(col, version).await.unwrap();
        r.retire_old_collection(col, 10).await.unwrap();
    }
    // Simulate a version from before capture of source metadata.
    sqlx::query(
        "UPDATE index_versions SET filter_sources_sha256=NULL WHERE tenant_id=$1 AND id=$2",
    )
    .bind(&tenant)
    .bind(version)
    .execute(&pool)
    .await
    .unwrap();
    for _ in 1..=7 {
        let legacy = r
            .source_filter(col, version, &prefixes, &[], None, None)
            .await
            .unwrap();
        assert_eq!(
            r.search_restricted(col, &prepared, version, None, Some(&legacy))
                .await
                .unwrap()
                .hits
                .len(),
            1
        );
    }
    let current: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(current, pid);
    blocker.rollback().await.unwrap();
}

// Creating a collection must not wait for a search that is still running,
// because every later search would then wait as well.
#[tokio::test]
async fn a_collection_is_created_and_used_while_a_search_is_running() {
    let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
        eprintln!("SKIPPED: MUNARIUM_TEST_DATABASE_URL is unset");
        return;
    };
    let tenant = format!("create-locks-{}", uuid::Uuid::new_v4());
    let store = PgStore::connect(&url, &tenant).await.unwrap();
    let r = PgRetrieval::new(store.pool().clone(), &tenant);
    let mut search = store.pool().begin().await.unwrap();
    sqlx::query("SELECT count(*) FROM collection_chunks WHERE collection_id = 'none'")
        .execute(&mut *search)
        .await
        .unwrap();
    let create = r.ensure_collection("new", "shape@1", 0, &[], None);
    let col = tokio::time::timeout(std::time::Duration::from_secs(30), create)
        .await
        .expect("creating a collection waited for the running search")
        .unwrap()
        .id;
    search.rollback().await.unwrap();

    // The partition has every index of the parent, and repeating is harmless.
    let (missing, attached): (i64, bool) = sqlx::query_as(
        "WITH leaf AS (SELECT c.oid FROM pg_class c JOIN pg_inherits ON inhrelid = c.oid
                        WHERE inhparent = 'collection_chunks'::regclass
                          AND pg_get_expr(c.relpartbound, c.oid) LIKE '%' || $1 || '%')
         SELECT (SELECT count(*) FROM pg_index WHERE indrelid = 'collection_chunks'::regclass)
              - (SELECT count(*) FROM pg_index WHERE indrelid IN (SELECT oid FROM leaf)),
                EXISTS (SELECT FROM leaf)",
    )
    .bind(&col)
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!((missing, attached), (0, true));
    let again = r
        .ensure_collection("new", "shape@1", 0, &[], None)
        .await
        .unwrap();
    assert_eq!(again.id, col);
    let (source, _, _) = r
        .put_source("", "text/plain", "one.txt", None, b"one searchable passage")
        .await
        .unwrap();
    r.bind_source(&col, &source, None).await.unwrap();
    let version = r
        .build_collection_index(&col, 500, 1, true)
        .await
        .unwrap()
        .id;
    assert_eq!(
        r.verify_collection_index(&version).await.unwrap()["chunks"],
        1
    );
}

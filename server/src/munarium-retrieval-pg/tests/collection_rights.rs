// SPDX-License-Identifier: Apache-2.0
//! A role that does not own the tables creates collections only by the function
//! of migration 0183, with the rights that the guide gives it. Reports itself
//! unavailable when MUNARIUM_TEST_DATABASE_URL is unset.

use munarium_retrieval_pg::{PgRetrieval, SearchParams};
use munarium_store_pg::PgStore;
use sqlx::{Connection, PgConnection, PgPool};

const PARTITIONS: &str =
    "SELECT count(*) FROM pg_inherits WHERE inhparent = 'collection_chunks'::regclass";

#[tokio::test]
async fn a_role_that_does_not_own_the_tables_creates_collections_by_the_function_only() {
    let Ok(base) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
        eprintln!("UNAVAILABLE: requires MUNARIUM_TEST_DATABASE_URL");
        return;
    };
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let database = format!("rights_{nanos:x}");
    let role = format!("{database}_app");
    let mut admin = PgConnection::connect(&base).await.unwrap();
    for sql in [
        format!("CREATE DATABASE {database}"),
        format!("CREATE ROLE {role} LOGIN PASSWORD 'throwaway'"),
    ] {
        sqlx::query(&sql).execute(&mut admin).await.unwrap();
    }
    let (head, query) = base.split_once('?').unwrap_or((&base, ""));
    let (server, _) = head.rsplit_once('/').unwrap();
    let url = format!("{server}/{database}?{query}");
    let (scheme, rest) = url.split_once("://").unwrap();
    let address = rest.split_once('@').map_or(rest, |(_, address)| address);
    let requests = format!("{scheme}://{role}:throwaway@{address}");

    // The database and the role go also after a failed assertion.
    let checked = check(url, requests, role.clone());
    let result = tokio::task::LocalSet::new()
        .run_until(async { tokio::task::spawn_local(checked).await })
        .await;
    for sql in [
        format!("DROP DATABASE {database} WITH (FORCE)"),
        format!("DROP ROLE {role}"),
    ] {
        sqlx::query(&sql).execute(&mut admin).await.unwrap();
    }
    result.unwrap();
}

async fn check(url: String, requests: String, role: String) {
    let owner = PgStore::connect(&url, "rights").await.unwrap();
    let owner = owner.pool();
    // The list of the guide, without the function.
    sqlx::raw_sql(&format!(
        "GRANT USAGE ON SCHEMA public TO {role};
         GRANT SELECT, INSERT, UPDATE, DELETE ON ALL TABLES IN SCHEMA public TO {role};
         GRANT USAGE, SELECT, UPDATE ON ALL SEQUENCES IN SCHEMA public TO {role}"
    ))
    .execute(owner)
    .await
    .unwrap();
    let pool = PgPool::connect(&requests).await.unwrap();
    let retrieval = PgRetrieval::new(pool.clone(), "rights");

    let refused = retrieval
        .ensure_collection("docs", "shape@1", 0, &[], None)
        .await
        .unwrap_err();
    assert!(
        refused
            .to_string()
            .contains("GRANT EXECUTE ON FUNCTION create_collection_partition"),
        "{refused}"
    );
    let left: (i64, i64) = sqlx::query_as(&format!(
        "SELECT (SELECT count(*) FROM collections), ({PARTITIONS})"
    ))
    .fetch_one(owner)
    .await
    .unwrap();
    assert_eq!(left, (0, 0), "a refused collection left something behind");

    sqlx::query(&format!(
        "GRANT EXECUTE ON FUNCTION create_collection_partition(text) TO {role}"
    ))
    .execute(owner)
    .await
    .unwrap();
    let collection = retrieval
        .ensure_collection("docs", "shape@1", 0, &[], None)
        .await
        .unwrap();
    let (source, _, _) = retrieval
        .put_source("", "text/plain", "a.txt", None, b"the handbook on vacation")
        .await
        .unwrap();
    retrieval
        .bind_source(&collection.id, &source, None)
        .await
        .unwrap();
    retrieval
        .build_collection_index(&collection.id, 2000, 1, true)
        .await
        .unwrap();
    let found = retrieval
        .search_collection(&collection.id, "vacation", SearchParams::default(), None)
        .await
        .unwrap();
    assert!(!found.hits.is_empty());

    let call = "SELECT create_collection_partition($1)";
    // It is the partition already.
    sqlx::query(call)
        .bind(&collection.id)
        .execute(&pool)
        .await
        .unwrap();
    for (id, code) in [
        ("col-00000000000000000000000000000000", "P0002"),
        ("col-0'; DROP TABLE collections; --", "22023"),
        ("books", "22023"),
        ("", "22023"),
    ] {
        let error = sqlx::query(call).bind(id).execute(&pool).await.unwrap_err();
        assert_eq!(state(&error), code, "{id}: {error}");
    }
    // A table that somebody else made under the name of a partition.
    let other = "a".repeat(32);
    sqlx::raw_sql(&format!(
        "INSERT INTO collections (tenant_id, id, name, shape_ref)
           VALUES ('rights', 'col-{other}', 'other', 'shape@1');
         CREATE TABLE collection_chunks_p_{other} (kept text)"
    ))
    .execute(owner)
    .await
    .unwrap();
    let error = sqlx::query(call)
        .bind(format!("col-{other}"))
        .execute(&pool)
        .await
        .unwrap_err();
    assert_eq!(state(&error), "42P07", "{error}");

    // The function gives no right to the role itself.
    for own in [
        "CREATE TABLE extra PARTITION OF collection_chunks FOR VALUES IN ('x')".to_string(),
        "CREATE TABLE extra (LIKE collection_chunks)".to_string(),
        format!(
            "ALTER TABLE collection_chunks DETACH PARTITION collection_chunks_p_{}",
            &collection.id[4..]
        ),
    ] {
        let error = sqlx::query(&own).execute(&pool).await.unwrap_err();
        assert_eq!(state(&error), "42501", "{own}: {error}");
    }
    let (definer, path, public): (bool, Vec<String>, bool) = sqlx::query_as(
        "SELECT prosecdef, proconfig,
                EXISTS (SELECT FROM aclexplode(proacl) a WHERE a.grantee = 0)
           FROM pg_proc WHERE oid = 'create_collection_partition(text)'::regprocedure",
    )
    .fetch_one(owner)
    .await
    .unwrap();
    assert!(definer && !public);
    assert_eq!(path, ["search_path=pg_catalog, public, pg_temp"]);

    pool.close().await;
    owner.close().await;
}

fn state(error: &sqlx::Error) -> String {
    error
        .as_database_error()
        .and_then(|e| e.code())
        .unwrap_or_default()
        .into_owned()
}

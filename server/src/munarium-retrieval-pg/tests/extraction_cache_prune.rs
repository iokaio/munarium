// SPDX-License-Identifier: Apache-2.0
//! Exercises the operator's prune SQL against current and historical revisions.

use munarium_retrieval_pg::PgRetrieval;
use munarium_store_pg::PgStore;

#[tokio::test]
async fn documented_prune_keeps_current_revisions_and_pinned_chunks() {
    let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
        eprintln!("SKIPPED: MUNARIUM_TEST_DATABASE_URL is unset");
        return;
    };
    let tenant = format!("prune-fixture-{}", uuid::Uuid::new_v4().simple());
    let store = PgStore::connect(&url, &tenant).await.unwrap();
    let pool = store.pool();
    let pg = PgRetrieval::new(pool.clone(), &tenant).with_extraction_reuse(true);
    let scope = pg
        .ensure_collection("prune-fixture", "para", 0, &[], None)
        .await
        .unwrap();
    let other = pg
        .ensure_collection("another-collection", "para", 0, &[], None)
        .await
        .unwrap();
    let shared_bytes = b"Fictional shared roster.";
    let (original, shared_hash, _) = pg
        .put_source("", "text/plain", "roster", None, shared_bytes)
        .await
        .unwrap();
    let (revised, stale_hash, _) = pg
        .put_source(
            "",
            "text/plain",
            "schedule",
            None,
            b"Fictional old schedule.",
        )
        .await
        .unwrap();
    for id in [&original, &revised] {
        pg.bind_source(&scope.id, id, None).await.unwrap();
    }
    pg.bind_source(&other.id, &revised, None).await.unwrap();
    let pin = pg
        .build_collection_index(&scope.id, 400, 0, false)
        .await
        .unwrap();
    pg.build_collection_index(&other.id, 400, 0, false)
        .await
        .unwrap();

    let (duplicate, _, _) = pg
        .put_source("", "text/plain", "copy", None, shared_bytes)
        .await
        .unwrap();
    pg.bind_source(&scope.id, &duplicate, None).await.unwrap();
    let (_, new_roster_hash, _) = pg
        .put_source("", "text/plain", "roster", None, b"Fictional new roster.")
        .await
        .unwrap();
    let (_, new_schedule_hash, _) = pg
        .put_source(
            "",
            "text/plain",
            "schedule",
            None,
            b"Fictional new schedule.",
        )
        .await
        .unwrap();
    // Only the hitting duplicate still points to the shared cache entry.
    pg.build_collection_index(&scope.id, 400, 1, false)
        .await
        .unwrap();

    let digests = "SELECT encode(content_sha256, 'hex') FROM extraction_cache
                   WHERE tenant_id=$1 AND collection_id=$2 ORDER BY 1";
    let before: Vec<String> = sqlx::query_scalar(digests)
        .bind(&tenant)
        .bind(&scope.id)
        .fetch_all(pool)
        .await
        .unwrap();
    assert_eq!(before.len(), 4);
    assert!(before.contains(&stale_hash));

    let doc = include_str!("../../../docs/guides/datastore.md");
    let (_, section) = doc.split_once("#### Prune the extraction cache").unwrap();
    let (_, code) = section.split_once("```sql\n").unwrap();
    let (script, _) = code.split_once("\n```").unwrap();
    let sql = script
        .replace(":'tenant'", &format!("'{}'", tenant.replace('\'', "''")))
        .replace(
            ":'collection_id'",
            &format!("'{}'", scope.id.replace('\'', "''")),
        );
    let mut writer = pool.begin().await.unwrap();
    sqlx::query("LOCK TABLE sources IN ROW EXCLUSIVE MODE")
        .execute(&mut *writer)
        .await
        .unwrap();
    let mut prune = pool.acquire().await.unwrap();
    let busy = sqlx::raw_sql(&sql).execute(&mut *prune).await.unwrap_err();
    assert_eq!(
        busy.as_database_error().unwrap().code().as_deref(),
        Some("55P03")
    );
    sqlx::query("ROLLBACK").execute(&mut *prune).await.unwrap();
    writer.rollback().await.unwrap();
    let still_present: Vec<String> = sqlx::query_scalar(digests)
        .bind(&tenant)
        .bind(&scope.id)
        .fetch_all(pool)
        .await
        .unwrap();
    assert_eq!(still_present, before);
    sqlx::raw_sql(&sql).execute(&mut *prune).await.unwrap();
    drop(prune);

    let after: Vec<String> = sqlx::query_scalar(digests)
        .bind(&tenant)
        .bind(&scope.id)
        .fetch_all(pool)
        .await
        .unwrap();
    let mut current = vec![shared_hash, new_roster_hash, new_schedule_hash];
    current.sort();
    assert_eq!(after, current);
    let outside: Vec<String> = sqlx::query_scalar(digests)
        .bind(&tenant)
        .bind(&other.id)
        .fetch_all(pool)
        .await
        .unwrap();
    assert_eq!(outside, [stale_hash]);
    let source_blobs: i64 =
        sqlx::query_scalar("SELECT count(*) FROM source_blobs WHERE tenant_id=$1")
            .bind(&tenant)
            .fetch_one(pool)
            .await
            .unwrap();
    assert_eq!(source_blobs, 3);
    let mut pinned_text = Vec::new();
    pg.export_collection_chunks(&scope.id, &pin.id, |chunk| {
        pinned_text.push(chunk.text);
        Ok(())
    })
    .await
    .unwrap();
    pinned_text.sort();
    assert_eq!(
        pinned_text,
        ["Fictional old schedule.", "Fictional shared roster."]
    );
}

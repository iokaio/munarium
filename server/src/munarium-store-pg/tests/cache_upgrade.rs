// SPDX-License-Identifier: Apache-2.0
//! Verify the old data and the limits independently of the Rust cache writer.

use sqlx::{migrate::Migrator, postgres::PgConnectOptions, PgPool};

#[tokio::test]
async fn extraction_storage_upgrade_keeps_rows_and_needs_a_decision() {
    let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
        return;
    };
    let admin = PgPool::connect(&url).await.unwrap();
    let name = format!("storage_{}", uuid::Uuid::new_v4().simple());
    sqlx::query(&format!("CREATE DATABASE {name}"))
        .execute(&admin)
        .await
        .unwrap();
    let options = url.parse::<PgConnectOptions>().unwrap().database(&name);
    let tasks = tokio::task::LocalSet::new();
    let result = tasks
        .run_until(async { tokio::task::spawn_local(upgrade(options)).await })
        .await;
    sqlx::query(&format!("DROP DATABASE {name} WITH (FORCE)"))
        .execute(&admin)
        .await
        .unwrap();
    result.unwrap();
}

async fn upgrade(options: PgConnectOptions) {
    let pool = PgPool::connect_with(options).await.unwrap();
    let migrate = |version| {
        let mut steps: Migrator = sqlx::migrate!("./migrations");
        steps.migrations.to_mut().retain(|m| m.version <= version);
        steps
    };
    migrate(124).run(&pool).await.unwrap();
    // On an empty database, both decisions start with the new values.
    // Roll the schema change back so the same database exercises the upgrade.
    let mut fresh = pool.begin().await.unwrap();
    sqlx::raw_sql(include_str!("../migrations/0125_document_defaults.sql"))
        .execute(&mut *fresh)
        .await
        .unwrap();
    let defaults: (bool, bool) = sqlx::query_as(
        "SELECT larger_cache, larger_workers FROM document_defaults WHERE singleton",
    )
    .fetch_one(&mut *fresh)
    .await
    .unwrap();
    assert_eq!(defaults, (true, true));
    fresh.rollback().await.unwrap();
    sqlx::raw_sql(
        "INSERT INTO collections (tenant_id, id, name, shape_ref)
         VALUES ('lake', 'col-piers', 'piers', 'para');
         INSERT INTO extraction_cache
         VALUES ('lake', 'col-piers', repeat('a',32)::bytea, repeat('b',32)::bytea,
                 'Fictional piers'::bytea, '[]'::bytea);
         INSERT INTO extraction_cache_sources
         VALUES ('lake', 'p1', 'col-piers', repeat('a',32)::bytea, repeat('b',32)::bytea)",
    )
    .execute(&pool)
    .await
    .unwrap();
    let snapshot = || {
        sqlx::query_as::<_, (String, String, String, String)>(
            "SELECT c.xmin::text, s.xmin::text, md5(c.text_bytes), md5(c.coordinates)
           FROM extraction_cache c JOIN extraction_cache_sources s
           USING (tenant_id, collection_id, content_sha256, descriptor_sha256)
          WHERE c.tenant_id='lake'",
        )
        .fetch_one(&pool)
    };
    let before = snapshot().await.unwrap();
    migrate(125).run(&pool).await.unwrap();
    assert_eq!(before, snapshot().await.unwrap());
    let current = || {
        sqlx::query_as::<_, (bool, bool)>(
            "SELECT larger_cache, larger_workers FROM document_defaults WHERE singleton",
        )
        .fetch_one(&pool)
    };
    assert_eq!(current().await.unwrap(), (false, false));
    sqlx::query("UPDATE document_defaults SET larger_cache=true WHERE singleton")
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(current().await.unwrap(), (true, false));
    sqlx::query(
        "UPDATE extraction_cache SET text_bytes=repeat('x',134217728)::bytea,
                 coordinates=repeat('y',16777216)::bytea WHERE tenant_id='lake'",
    )
    .execute(&pool)
    .await
    .unwrap();
    for (column, limit) in [
        ("text_bytes", "extraction_cache_text_bytes_check"),
        ("coordinates", "extraction_cache_coordinates_check"),
    ] {
        let error = sqlx::query(&format!(
            "UPDATE extraction_cache SET {column}={column}||'x'::bytea WHERE tenant_id='lake'"
        ))
        .execute(&pool)
        .await
        .unwrap_err();
        assert_eq!(error.as_database_error().unwrap().constraint(), Some(limit));
    }
    // PgStore::connect runs this migrator before it reads a flag or cache row.
    // The database holds an entry above both former limits at this point.
    migrate(128).run(&pool).await.unwrap();
    assert!(matches!(
        migrate(127).run(&pool).await,
        Err(sqlx::migrate::MigrateError::VersionMissing(128))
    ));
    // Simulate an accepted worker change with a queued build. A replica
    // started with the old settings must leave that work for a new process.
    sqlx::raw_sql(
        "UPDATE document_defaults SET larger_workers=true;
         INSERT INTO index_build_jobs (tenant_id,job_id,kind,scope_kind,scope_id,state,requested_by)
           VALUES ('lake','bjob-still-queued','direct','collection','col-piers','pending','test');",
    )
    .execute(&pool)
    .await
    .unwrap();
    let stale = munarium_store_pg::jobs::BuildJobs::new(pool.clone()).with_worker_defaults(false);
    let result = stale.claim_any("earlier", 60, 2).await;
    assert!(matches!(result, Err(e) if e.to_string().contains("restart")));
    let fresh = munarium_store_pg::jobs::BuildJobs::new(pool.clone()).with_worker_defaults(true);
    let job = fresh.claim_any("restarted", 60, 2).await.unwrap().unwrap();
    assert_eq!(job.attempts, 1);
    pool.close().await;
}

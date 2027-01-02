// SPDX-License-Identifier: Apache-2.0
//! A private database lets us test the deployment-wide command and job gate
//! without counting, updating or draining another test's rows.

use serde_json::Value;
use sqlx::{PgPool, Row};

#[tokio::test]
async fn document_defaults_require_the_reviewed_effect() {
    let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
        return;
    };
    let admin = PgPool::connect(&url).await.unwrap();
    let name = format!("adoption_{}", uuid::Uuid::new_v4().simple());
    sqlx::query(&format!("CREATE DATABASE {name}"))
        .execute(&admin)
        .await
        .unwrap();
    sqlx::query(&format!("ALTER DATABASE {name} SET lock_timeout = '3s'"))
        .execute(&admin)
        .await
        .unwrap();
    let mut db = reqwest::Url::parse(&url).unwrap();
    db.set_path(&name);
    let result = tokio::task::LocalSet::new()
        .run_until(async { tokio::task::spawn_local(check(db.to_string())).await })
        .await;
    sqlx::query(&format!("DROP DATABASE {name} WITH (FORCE)"))
        .execute(&admin)
        .await
        .unwrap();
    result.unwrap();
}

// A failed exit code names the line of the call in the test.
#[track_caller]
fn preview_at(url: &str, flag: &str) -> Value {
    command(url, flag, None, 0)
}

#[track_caller]
fn accept_at(url: &str, flag: &str, review: &Value, expected: i32) -> Value {
    command(
        url,
        flag,
        Some(review["review"].as_str().unwrap()),
        expected,
    )
}

#[track_caller]
fn command(url: &str, flag: &str, review: Option<&str>, expected: i32) -> Value {
    let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_munarium-server"));
    for (k, _) in std::env::vars() {
        if k.starts_with("MUNARIUM_") {
            cmd.env_remove(k);
        }
    }
    cmd.env("MUNARIUM_STORE", "postgres")
        .env("MUNARIUM_DATABASE_URL", url)
        .env("MUNARIUM_AUTH_MODE", "disabled")
        .arg("document-defaults");
    if let Some(digest) = review {
        cmd.args(["accept", "--review", digest, "--actor", "shift lead"]);
    } else {
        cmd.arg("preview");
    }
    let output = cmd
        .args(["--switch", flag, "--expected-replicas", "2"])
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(expected),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    if expected == 1 {
        assert!(output.stdout.is_empty());
        return Value::Null;
    }
    serde_json::from_slice(&output.stdout).unwrap()
}

async fn check(url: String) {
    let store = munarium_store_pg::PgStore::connect(&url, "lake")
        .await
        .unwrap();
    let pool = store.pool();
    sqlx::raw_sql(
        "UPDATE document_defaults SET larger_cache=false, larger_workers=false;
         INSERT INTO collections (tenant_id,id,name,shape_ref)
           VALUES ('lake','col-piers','piers','para'), ('lake','col-new','new','para');
         INSERT INTO sources (tenant_id,source_id,filename,content_hash,media_type,blob_uri,storage_backend,bytes_len,extraction_method)
           VALUES ('lake','src-1','first.pdf',repeat('a',64),'application/pdf','first','pg',13,'ocr'),
                  ('lake','src-2','other.txt',repeat('b',64),'text/plain','other','pg',7,NULL);
         INSERT INTO collection_sources (tenant_id,collection_id,source_id)
           VALUES ('lake','col-piers','src-1'),('lake','col-new','src-2');
         INSERT INTO index_versions (tenant_id,id,shape_ref,collection_id,manifest,active)
           VALUES ('lake','idx-1','para','col-piers','{\"extractors\":\"extract@1[docx@1,old-pdf]\"}',true);"
    ).execute(pool).await.unwrap();
    let workers = "larger_workers";
    let cache = "larger_cache";
    let absent = preview_at(&url, workers);
    assert_eq!(absent["effect"]["live"], 0);
    assert_eq!(absent["effect"]["impact"]["collections"], "unknown");
    assert!(accept_at(&url, workers, &absent, 3)
        .to_string()
        .contains("shortfall"));

    sqlx::raw_sql(
        "INSERT INTO server_replica_heartbeats
         (environment_id,replica_id,instance_id,version,plane,replica_count,capabilities,
          started_at,last_seen_at,expires_at,document_pool_bytes,document_worker_bytes,
          document_worker_identity,document_next_identity,running_larger_cache,running_larger_workers)
         SELECT 'local',id,id,'test',plane,2,ARRAY['document-defaults'],
                now(),now(),now()+interval '1 hour',4294967296,2952798208,'old-pdf','new-pdf',false,false
         FROM (VALUES ('r-a','rest'),('r-b','builder')) AS v(id,plane);"
    ).execute(pool).await.unwrap();
    let sql = |s| sqlx::query(s).execute(pool);
    // Keep an upload transaction open across the count. The review must
    // read a consistent snapshot without a table lock that stops uploads.
    let mut upload = pool.begin().await.unwrap();
    sqlx::query("UPDATE sources SET bytes_len=99 WHERE source_id='src-1'")
        .execute(&mut *upload)
        .await
        .unwrap();
    let first = preview_at(&url, workers);
    upload.rollback().await.unwrap();
    assert_eq!(first["effect"]["impact"]["collections"], 1);
    assert_eq!(first["effect"]["impact"]["documents"], 1);
    assert_eq!(first["effect"]["impact"]["bytes"], 13);
    assert_eq!(first["effect"]["impact"]["recorded_ocr"], 1);
    assert_eq!(first["effect"]["impact"]["paid"], "unknown");
    assert!(!first.to_string().contains("piers"));
    assert_eq!(
        first["effect"]["impact"]["collections_without_active_index"],
        1
    );
    sql(
        "INSERT INTO index_versions (tenant_id,id,shape_ref,collection_id,manifest,active)
         VALUES ('lake','idx-2','para','col-new','{}',true)",
    )
    .await
    .unwrap();
    assert_eq!(
        preview_at(&url, workers)["effect"]["impact"]["documents"],
        "unknown"
    );
    sql("UPDATE index_versions SET manifest='{\"extractors\":\"extract@1[new-pdf]\"}' WHERE id='idx-2'").await.unwrap();
    assert_eq!(
        preview_at(&url, workers)["effect"]["impact"]["documents"],
        1
    );
    sql("UPDATE index_versions SET manifest='{\"extractors\":\"extract@1[old-pdf]\"}' WHERE id='idx-2'").await.unwrap();
    sql("INSERT INTO collection_sources (tenant_id,collection_id,source_id) VALUES ('lake','col-new','src-1')").await.unwrap();
    let shared = preview_at(&url, workers);
    assert_eq!(shared["effect"]["impact"]["documents"], 3);
    assert_eq!(shared["effect"]["impact"]["recorded_ocr"], 2);
    assert_eq!(shared["effect"]["impact"]["bytes"], 33);
    sql("INSERT INTO source_retention (tenant_id,source_id,path,denied) VALUES ('lake','src-1','first.pdf',true)").await.unwrap();
    let denied = preview_at(&url, workers);
    assert_eq!(denied["effect"]["impact"]["documents"], 1);
    assert_eq!(denied["effect"]["impact"]["recorded_ocr"], 0);
    sql("DELETE FROM source_retention").await.unwrap();
    sql("DELETE FROM index_versions WHERE id='idx-2'")
        .await
        .unwrap();
    sql("UPDATE server_replica_heartbeats SET document_next_identity='pinned' WHERE replica_id='r-b'").await.unwrap();
    assert_eq!(
        preview_at(&url, workers)["effect"]["impact"]["documents"],
        "unknown"
    );
    assert!(accept_at(&url, workers, &preview_at(&url, workers), 3)
        .to_string()
        .contains("inconsistent"));
    sql("UPDATE server_replica_heartbeats SET document_worker_identity='old-pdf;slots=2', document_next_identity='old-pdf;slots=4'").await.unwrap();
    assert_eq!(
        preview_at(&url, workers)["effect"]["impact"]["documents"],
        1
    );
    sql("UPDATE server_replica_heartbeats SET document_worker_identity='old-pdf',document_next_identity='new-pdf'").await.unwrap();
    sql("UPDATE sources SET content_hash=repeat('c',64);")
        .await
        .unwrap();
    sql("UPDATE server_replica_heartbeats SET last_seen_at=clock_timestamp()")
        .await
        .unwrap();
    assert_eq!(first["review"], preview_at(&url, workers)["review"]);
    sql("UPDATE server_replica_heartbeats SET document_pool_bytes=document_pool_bytes+1 WHERE replica_id='r-a'").await.unwrap();
    let changed_pool = accept_at(&url, workers, &first, 3);
    assert_eq!(changed_pool["reason"], "stale preview");
    sql("UPDATE server_replica_heartbeats SET document_pool_bytes=document_pool_bytes-1 WHERE replica_id='r-a'").await.unwrap();
    sql("INSERT INTO collection_sources (tenant_id,collection_id,source_id) VALUES ('lake','col-piers','src-2')").await.unwrap();
    let refused = accept_at(&url, workers, &first, 3);
    assert_eq!(refused["effect"]["impact"]["documents"], 2);
    assert_eq!(refused["effect"]["impact"]["bytes"], 20);
    assert_ne!(first["review"], refused["review"]);
    assert!(refused.to_string().contains("stale"));
    for (change, reason) in [
        ("capabilities='{}'", "capability"),
        ("document_pool_bytes=NULL", "pool"),
        ("document_next_identity=NULL", "profile"),
        ("document_worker_bytes=5000000000", "5000000000"),
        ("running_larger_workers=NULL", "running"),
        ("document_pool_bytes=100", "2952798208"),
        ("environment_id='other'", "environment"),
        ("expires_at=now()", "shortfall"),
    ] {
        sqlx::query(&format!(
            "UPDATE server_replica_heartbeats SET {change} WHERE replica_id='r-b'"
        ))
        .execute(pool)
        .await
        .unwrap();
        // Shown when the test fails: which change was being tried.
        eprintln!("r-b: {change}");
        let refused = accept_at(&url, workers, &preview_at(&url, workers), 3).to_string();
        assert!(refused.contains(reason), "{refused}");
        if reason != "shortfall" {
            assert!(refused.contains("r-b"));
        }
        sql("UPDATE server_replica_heartbeats SET capabilities=ARRAY['document-defaults'],document_pool_bytes=4294967296,document_worker_bytes=2952798208,document_next_identity='new-pdf',
             running_larger_workers=false, replica_count=2, environment_id='local', expires_at=now()+interval '1 hour' WHERE replica_id='r-b'").await.unwrap();
    }

    // The count that a Server states in MUNARIUM_REPLICA_COUNT is not compared,
    // so that an autoscaler can run: only the number of live Servers is.
    sql("UPDATE server_replica_heartbeats SET replica_count=3 WHERE replica_id='r-b'")
        .await
        .unwrap();
    let other_count = preview_at(&url, workers);
    assert_eq!(other_count["effect"]["replicas"][1]["replica_count"], 3);
    assert_eq!(other_count["effect"]["refusals"], serde_json::json!([]));
    sql("UPDATE server_replica_heartbeats SET replica_count=2 WHERE replica_id='r-b'")
        .await
        .unwrap();

    sql("INSERT INTO index_build_jobs (tenant_id,job_id,kind,scope_kind,scope_id,state,requested_by)
        VALUES ('lake','bjob-active','direct','collection','col-piers','running','test')").await.unwrap();
    let busy = accept_at(&url, workers, &preview_at(&url, workers), 3);
    assert!(busy.to_string().contains("bjob-active"));
    assert!(busy.to_string().contains("lake"));
    let sizes = preview_at(&url, cache);
    assert_eq!(sizes["effect"]["impact"]["collections"], 0);
    assert_eq!(sizes["effect"]["impact"]["paid"], 0);
    assert_eq!(
        sizes["effect"]["impact"]["extra_bytes_per_revision"],
        127 * 1024 * 1024
    );
    let mut held = pool.begin().await.unwrap();
    sqlx::query("SELECT singleton FROM document_defaults FOR KEY SHARE")
        .execute(&mut *held)
        .await
        .unwrap();
    accept_at(&url, cache, &sizes, 0);
    held.rollback().await.unwrap();
    let flags = || {
        sqlx::query_as::<_, (bool, bool)>(
            "SELECT larger_cache, larger_workers FROM document_defaults",
        )
        .fetch_one(pool)
    };
    assert_eq!(flags().await.unwrap(), (true, false));
    assert_eq!(
        preview_at(&url, cache)["effect"]["replicas"][0]["restart_required"],
        true
    );
    accept_at(&url, cache, &sizes, 3);
    sql("UPDATE index_build_jobs SET state='pending'")
        .await
        .unwrap();
    let ready = preview_at(&url, workers);
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("SELECT larger_workers FROM document_defaults FOR KEY SHARE")
        .execute(&mut *tx)
        .await
        .unwrap();
    assert!(accept_at(&url, workers, &ready, 3)
        .to_string()
        .contains("build"));
    tx.rollback().await.unwrap();
    // An audit write failure rolls the switch back too.
    sql("ALTER TABLE document_defaults_history ADD CONSTRAINT test_audit_failure CHECK (switch_name <> 'larger_workers')").await.unwrap();
    let failed = command(&url, workers, ready["review"].as_str(), 1);
    assert!(failed.is_null());
    assert_eq!(flags().await.unwrap(), (true, false));
    sql("ALTER TABLE document_defaults_history DROP CONSTRAINT test_audit_failure")
        .await
        .unwrap();
    // Historical metadata can be incomplete even on a fully ready fleet.
    // An operator must explicitly review that uncertainty.
    sql("UPDATE index_versions SET manifest='{}' WHERE id='idx-1'")
        .await
        .unwrap();
    let unknown = accept_at(&url, workers, &ready, 3);
    assert_eq!(unknown["reason"], "stale preview");
    assert_eq!(unknown["effect"]["impact"]["collections"], "unknown");
    let ready = preview_at(&url, workers);
    let version = || {
        sqlx::query_scalar::<_, String>("SELECT xmin::text FROM index_versions WHERE id='idx-1'")
            .fetch_one(pool)
    };
    let original = version().await.unwrap();
    accept_at(&url, workers, &ready, 0);
    assert_eq!(version().await.unwrap(), original);
    assert_eq!(flags().await.unwrap(), (true, true));
    assert_eq!(
        preview_at(&url, workers)["effect"]["replicas"][1]["restart_required"],
        true
    );
    let rows=sqlx::query("SELECT switch_name, operator_label, database_role=current_user AS attributed, reviewed_effect, review_sha256
                         FROM document_defaults_history ORDER BY switch_name").fetch_all(pool).await.unwrap();
    assert_eq!(rows.len(), 2);
    for (row, review) in rows.iter().zip([sizes, ready]) {
        assert_eq!(row.get::<String, _>("operator_label"), "shift lead");
        assert!(row.get::<bool, _>("attributed"));
        assert_eq!(row.get::<String, _>("review_sha256"), review["review"]);
        assert_eq!(row.get::<Value, _>("reviewed_effect"), review["effect"]);
    }
    assert_eq!(
        sqlx::query_scalar::<_, String>("SELECT id FROM index_versions WHERE active")
            .fetch_all(pool)
            .await
            .unwrap(),
        ["idx-1"]
    );
    assert_eq!(
        sqlx::query_as::<_, (String, i32)>("SELECT state,attempts FROM index_build_jobs")
            .fetch_all(pool)
            .await
            .unwrap(),
        [("pending".into(), 0)]
    );
}

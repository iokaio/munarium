// SPDX-License-Identifier: Apache-2.0
use super::*;
use crate::{config::AuthMode, providers_api::usage_tests::test_config};
use axum::{body::Body, http::Request};
use serde_json::{json, Value};
use tower::ServiceExt;

struct Client {
    state: Arc<AppState>,
    tenant: String,
}

impl Client {
    async fn new(database: bool) -> Self {
        let url = database.then(|| std::env::var("MUNARIUM_TEST_DATABASE_URL").unwrap());
        let mut cfg = test_config(url, AuthMode::Static(vec![]), false);
        cfg.token_secret = Some(uuid::Uuid::new_v4().as_bytes().repeat(2));
        cfg.require_uid = true;
        Self {
            state: AppState::new(cfg).await.unwrap(),
            tenant: uuid::Uuid::new_v4().to_string(),
        }
    }

    async fn call(&self, scope: &str, path: &str, data: Value, expected: u16) -> Value {
        let token = munarium_access::issue(
            self.state.config.token_secret.as_deref().unwrap(),
            "loader",
            &self.tenant,
            0,
            vec![],
            vec![scope.to_string()],
            None,
            300,
            uuid::Uuid::new_v4().to_string(),
        )
        .unwrap()
        .0;
        let url = format!("/v1/ingest/bulk{path}");
        let req = if data.is_null() {
            Request::get(url)
        } else {
            Request::post(url)
        };
        let req = req
            .header("x-munarium-uid", "loader")
            .header("authorization", format!("Bearer {token}"))
            .header("content-type", "application/json")
            .body(if data.is_null() {
                Body::empty()
            } else {
                Body::from(data.to_string())
            })
            .unwrap();
        let res = crate::rest::router(self.state.clone())
            .oneshot(req)
            .await
            .unwrap();
        let code = res.status().as_u16();
        let bytes = axum::body::to_bytes(res.into_body(), 256 * 1024)
            .await
            .unwrap();
        let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        assert_eq!(code, expected, "{path} returned {body}");
        body
    }

    async fn request(&self, path: &str, data: Value, expected: u16) -> Value {
        self.call("ingest", path, data, expected).await
    }

    async fn open(&self, total: usize) -> String {
        let body = self
            .request("/manifest", json!({"total":total,"label":"test"}), 200)
            .await;
        assert_eq!(body["status"], "collecting");
        assert_eq!(body["received"], 0);
        assert_eq!(body["total"], total);
        body["bulk_id"].as_str().unwrap().to_owned()
    }
}

#[tokio::test]
async fn manifest_routes_require_ingest_and_limit_the_request() {
    let c = Client::new(false).await;
    for path in [
        "/manifest",
        "/example/parts",
        "/example/seal",
        "/example/cancel",
        "/example/needed",
    ] {
        c.call(
            "query",
            path,
            if path.ends_with("needed") {
                Value::Null
            } else {
                json!({})
            },
            403,
        )
        .await;
    }
    for total in [0, 1_000_001] {
        c.request("/manifest", json!({"total":total}), 400).await;
    }
    c.request(
        "/example/parts",
        json!({"part":1,"files":[],"extra":"x".repeat(3*1024*1024)}),
        400,
    )
    .await;
    let over = "x".repeat(crate::rest::DEFAULT_BODY_LIMIT);
    c.request(
        "/example/parts",
        json!({"part":1,"files":[],"extra":over}),
        413,
    )
    .await;
}

#[tokio::test]
#[cfg_attr(not(munarium_test_database), ignore = "PostgreSQL required")]
async fn unfinished_list_cannot_complete_even_on_a_previous_replica() {
    let c = Client::new(true).await;
    let id = c.open(2).await;
    let old: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM bulk_uploads WHERE tenant_id=$1 AND bulk_id=$2)",
    )
    .bind(&c.tenant)
    .bind(&id)
    .fetch_one(c.state.pg_pool().unwrap())
    .await
    .unwrap();
    assert!(!old);
    for route in ["seal", "complete", "chunk"] {
        c.request(
            &format!("/{id}/{route}"),
            json!({"files":[{"filename":"a","media_type":"text/plain","content_base64":"YQ=="}]}),
            400,
        )
        .await;
    }
    c.request(&format!("/{id}/needed"), Value::Null, 400).await;
    let other = Client {
        state: c.state.clone(),
        tenant: "other".into(),
    };
    other.request(&format!("/{id}"), Value::Null, 404).await;
    let st = c.request(&format!("/{id}"), Value::Null, 200).await;
    assert_eq!(st["status"], "collecting");
    assert_eq!(st["next_part"], 1);
    assert_eq!(st["part_sizes"], json!([]));
}

fn entry(name: &str) -> Value {
    json!({"filename":name, "sha256":hex::encode(sha2::Sha256::digest(b"a")), "bytes_len":1, "media_type":"text/plain"})
}

fn chunk(name: &str, contents: &str) -> Value {
    json!({"files":[{"filename":name,"content_base64":contents,"media_type":"text/plain"}]})
}

#[tokio::test]
#[cfg_attr(not(munarium_test_database), ignore = "PostgreSQL required")]
async fn manifest_retries_totals_paging_and_chunk_accounting() {
    let c = Client::new(true).await;
    let id = c.open(3).await;
    let parts = format!("/{id}/parts");
    let seal = format!("/{id}/seal");
    let status = format!("/{id}");
    let complete = format!("/{id}/complete");
    let upload = format!("/{id}/chunk");
    let first = json!({"part":1,"files":[entry("b"),entry("a")]});
    let gap = c
        .request(&parts, json!({"part":2,"files":[entry("c")]}), 400)
        .await;
    assert!(gap.to_string().contains("expected part 1"));
    for name in ["../a", "/a", ""] {
        c.request(&parts, json!({"part":1,"files":[entry(name)]}), 400)
            .await;
    }
    let (first_a, first_b) = tokio::join!(
        c.request(&parts, first.clone(), 200),
        c.request(&parts, first.clone(), 200)
    );
    assert_eq!(first_a, first_b);
    assert_eq!(first_a["received"], 2);
    c.request(
        &parts,
        json!({"part":1,"files":[entry("a"),entry("b")]}),
        400,
    )
    .await;
    for field in ["filename", "sha256", "bytes_len", "media_type"] {
        let mut changed = first.clone();
        changed["files"][0][field] = match field {
            "bytes_len" => json!(2),
            "sha256" => json!("2".repeat(64)),
            _ => json!("different"),
        };
        let error = c.request(&parts, changed, 400).await;
        assert!(error.to_string().contains("part 1"));
    }
    c.request(&seal, json!({}), 400).await;
    c.request(&parts, json!({"part":2,"files":[entry("a")]}), 400)
        .await;
    c.request(
        &parts,
        json!({"part":2,"files":[entry("c"),entry("d")]}),
        400,
    )
    .await;
    let progress = c.request(&status, Value::Null, 200).await;
    assert_eq!(progress["next_part"], 2);
    assert_eq!(progress["part_sizes"], json!([2]));
    assert_eq!(progress["pending"], 2);
    let last = json!({"part":2,"files":[entry("c")]});
    c.request(&parts, last.clone(), 200).await;
    c.request(&complete, json!({}), 400).await;
    for _ in 0..2 {
        assert_eq!(c.request(&seal, json!({}), 200).await["status"], "open");
    }
    c.request(&parts, last, 200).await;
    c.request(&parts, json!({"part":3,"files":[entry("d")]}), 400)
        .await;
    let unpaged = c
        .request(&format!("{status}?include_needed=true"), Value::Null, 400)
        .await;
    assert!(unpaged.to_string().contains("/needed"));
    let page = c
        .request(&format!("{status}/needed?limit=2"), Value::Null, 200)
        .await;
    assert_eq!(page["needed"], json!(["a", "b"]));
    assert_eq!(page["next_after"], "b");
    let incomplete = c.request(&complete, json!({}), 200).await;
    assert_eq!(incomplete["missing_count"], 3);
    for _ in 0..2 {
        let s = c.request(&upload, chunk("a", "YQ=="), 200).await;
        assert_eq!(
            (s["stored"].as_u64(), s["pending"].as_u64()),
            (Some(1), Some(2))
        );
    }
    assert_eq!(
        c.request(&upload, chunk("b", "eA=="), 200).await["failed"],
        1
    );
    let tail = c
        .request(
            &format!("{status}/needed?after=b&limit=2"),
            Value::Null,
            200,
        )
        .await;
    assert_eq!(tail["needed"], json!(["c"]));
    assert!(tail["next_after"].is_null());
    for name in ["b", "c"] {
        let s = c.request(&upload, chunk(name, "YQ=="), 200).await;
        assert_eq!(s["failed"], 0);
    }
    let done = c.request(&complete, json!({}), 200).await;
    assert_eq!(done["status"], "completed");
    assert_eq!(done["stored"], 3);
    c.request(&upload, chunk("a", "eA=="), 400).await;
    let after = c.request(&status, Value::Null, 200).await;
    assert_eq!(after["failed"], 0);
    assert_eq!(after["stored"], 3);
    let db = c.state.pg_pool().unwrap();
    // The previous replica only knows bulk_uploads, even after seal and completion.
    let old: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM bulk_uploads WHERE tenant_id=$1 AND bulk_id=$2)",
    )
    .bind(&c.tenant)
    .bind(&id)
    .fetch_one(db)
    .await
    .unwrap();
    assert!(!old);
    sqlx::query(
        "UPDATE sources SET content_hash=repeat('f',64) WHERE tenant_id=$1 AND filename='b'",
    )
    .bind(&c.tenant)
    .execute(db)
    .await
    .unwrap();
    let drift = c.request(&complete, json!({}), 200).await;
    assert_eq!(drift["mismatched"], json!(["b"]));
    assert_eq!(drift["status"], "incomplete");
}

#[tokio::test]
#[cfg_attr(not(munarium_test_database), ignore = "PostgreSQL required")]
async fn four_collecting_lists_per_tenant_and_bounded_cleanup() {
    let c = Client::new(true).await;
    let db = c.state.pg_pool().unwrap();
    let id = c.open(5001).await;
    let files = (0..5001)
        .map(|n| entry(&format!("{n}.txt")))
        .collect::<Vec<_>>();
    c.request(
        &format!("/{id}/parts"),
        json!({"part":1,"files":files}),
        200,
    )
    .await;
    let expiring = c.open(5001).await;
    c.open(1).await;
    c.open(1).await;
    let refusal = c.request("/manifest", json!({"total":1}), 400).await;
    let reason = refusal.to_string();
    assert!(reason.contains('4') && reason.contains("/cancel"));
    let other = Client {
        state: c.state.clone(),
        tenant: uuid::Uuid::new_v4().to_string(),
    };
    other.open(1).await;
    other
        .request(&format!("/{id}/cancel"), json!({}), 404)
        .await;
    c.request(&format!("/{id}/cancel"), json!({}), 200).await;
    c.request(&format!("/{id}/seal"), json!({}), 400).await;
    let remaining = || {
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM bulk_upload_files WHERE tenant_id=$1 AND bulk_id=$2",
        )
        .bind(&c.tenant)
        .bind(&id)
        .fetch_one(db)
    };
    assert_eq!(remaining().await.unwrap(), 1);
    c.open(1).await;
    assert_eq!(remaining().await.unwrap(), 0);
    let files = (0..5001)
        .map(|n| entry(&format!("{n}.txt")))
        .collect::<Vec<_>>();
    c.request(
        &format!("/{expiring}/parts"),
        json!({"part":1,"files":files}),
        200,
    )
    .await;
    sqlx::query("UPDATE bulk_manifests SET expires_at=now()-interval '1 second' WHERE tenant_id=$1 AND bulk_id=$2")
        .bind(&c.tenant).bind(&expiring).execute(db).await.unwrap();
    c.request(&format!("/{expiring}/seal"), json!({}), 400)
        .await;
    assert_eq!(
        c.request(&format!("/{expiring}"), Value::Null, 200).await["status"],
        "expired"
    );
    c.open(1).await;
    let left: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM bulk_upload_files WHERE tenant_id=$1 AND bulk_id=$2",
    )
    .bind(&c.tenant)
    .bind(&expiring)
    .fetch_one(db)
    .await
    .unwrap();
    assert_eq!(left, 1);
}

#[tokio::test]
#[cfg_attr(not(munarium_test_database), ignore = "PostgreSQL required")]
async fn completion_and_chunk_share_the_header_lock() {
    use std::time::Duration;
    let c = Client::new(true).await;
    let db = c.state.pg_pool().unwrap();
    let id = c.open(1).await;
    c.request(
        &format!("/{id}/parts"),
        json!({"part":1,"files":[entry("a")]}),
        200,
    )
    .await;
    c.request(&format!("/{id}/seal"), json!({}), 200).await;
    let upload = format!("/{id}/chunk");
    let finish = format!("/{id}/complete");

    // Queue both real requests on the same row, in a known order. Await
    // the first waiter before starting the second, then release the row.
    for first_chunk in [true, false] {
        let mut tx = db.begin().await.unwrap();
        let pid:i32=sqlx::query_scalar("SELECT pg_backend_pid() FROM bulk_manifests WHERE tenant_id=$1 AND bulk_id=$2 FOR UPDATE")
            .bind(&c.tenant).bind(&id).fetch_one(&mut *tx).await.unwrap();
        let waiting = |n: i64| async move {
            tokio::time::timeout(Duration::from_secs(10), async {
                loop {
                    let count: i64 = sqlx::query_scalar(
                        "WITH RECURSIVE waiters(pid) AS (
                            SELECT $1::int UNION SELECT a.pid FROM pg_stat_activity a JOIN waiters w
                            ON w.pid=ANY(pg_blocking_pids(a.pid))
                         ) SELECT count(*)-1 FROM waiters",
                    )
                    .bind(pid)
                    .fetch_one(db)
                    .await
                    .unwrap();
                    if count >= n {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            })
            .await
            .expect("requests did not queue on the header");
        };
        let put = async {
            if !first_chunk {
                waiting(1).await;
            }
            c.request(
                &upload,
                if first_chunk {
                    chunk("a", "YQ==")
                } else {
                    chunk("a", "eA==")
                },
                if first_chunk { 200 } else { 400 },
            )
            .await
        };
        let done = async {
            if first_chunk {
                waiting(1).await;
            }
            c.request(&finish, json!({}), 200).await
        };
        let release = async {
            waiting(2).await;
            tx.commit().await.unwrap();
        };
        let (_, answer, ()) = tokio::join!(put, done, release);
        assert_eq!(answer["status"], "completed");
        assert_eq!(answer["stored"], 1);
        let status = c.request(&format!("/{id}"), Value::Null, 200).await;
        assert_eq!(status["failed"], 0);
        assert_eq!(status["stored"], 1);
        if first_chunk {
            // Restore the same fully uploaded fixture to its pre-completion state.
            sqlx::query("UPDATE bulk_manifests SET status='open',completed_at=NULL WHERE tenant_id=$1 AND bulk_id=$2")
                .bind(&c.tenant).bind(&id).execute(db).await.unwrap();
        }
    }
}

#[tokio::test]
#[cfg_attr(not(munarium_test_database), ignore = "PostgreSQL required")]
async fn single_request_and_multipart_share_validation_and_matching() {
    let c = Client::new(true).await;
    let legacy = c
        .request("", json!({"files":[entry("x"),entry("y"),entry("z")]}), 200)
        .await;
    assert_eq!(legacy["needed"], json!(["x", "y", "z"]));
    let old = legacy["bulk_id"].as_str().unwrap();
    let status = c
        .request(&format!("/{old}?include_needed=true"), Value::Null, 200)
        .await;
    assert_eq!(status["needed"], legacy["needed"]);
    for field in ["received", "next_part", "part_sizes", "next_parts_after"] {
        assert!(status.get(field).is_none());
    }
    c.request(&format!("/{old}/chunk"), chunk("x", "YQ=="), 200)
        .await;
    let id = c.open(2).await;
    c.request(
        &format!("/{id}/parts"),
        json!({"part":1,"files":[entry("x"),entry("z")]}),
        200,
    )
    .await;
    let progress = c.request(&format!("/{id}"), Value::Null, 200).await;
    assert_eq!(progress["skipped_existing"], 1);
    assert_eq!(progress["pending"], 1);
    let inventory = op_recent_bulk_uploads(&c.state, &c.tenant, 10)
        .await
        .unwrap();
    assert_eq!(inventory.len(), 2);
    assert!(inventory.iter().any(|s| s.bulk_id == old && s.stored == 1));
    let list = inventory.iter().find(|s| s.bulk_id == id).unwrap();
    assert_eq!(list.status, "collecting");
    assert_eq!((list.total, list.pending, list.skipped), (2, 1, 1));
    let db = c.state.pg_pool().unwrap();
    sqlx::query("UPDATE bulk_manifests SET expires_at=now()+interval '1 hour' WHERE tenant_id=$1 AND bulk_id=$2")
        .bind(&c.tenant).bind(&id).execute(db).await.unwrap();
    c.request(&format!("/{id}/seal"), json!({}), 200).await;
    let sealed = c.request(&format!("/{id}"), Value::Null, 200).await;
    c.request(&format!("/{id}/seal"), json!({}), 200).await;
    let again = c.request(&format!("/{id}"), Value::Null, 200).await;
    assert_eq!(sealed["expires_at"], again["expires_at"]);
    let new_week:bool=sqlx::query_scalar("SELECT expires_at BETWEEN now()+interval '6 days 23 hours' AND now()+interval '7 days' FROM bulk_manifests WHERE tenant_id=$1 AND bulk_id=$2")
        .bind(&c.tenant).bind(&id).fetch_one(db).await.unwrap();
    assert!(new_week);
    c.request(&format!("/{id}/cancel"), json!({}), 400).await;
}

#[tokio::test]
#[cfg_attr(not(munarium_test_database), ignore = "PostgreSQL required")]
async fn interrupted_chunk_rolls_back_the_file_and_its_header_delta() {
    let c = Client::new(true).await;
    let db = c.state.pg_pool().unwrap();
    let id = c.open(2).await;
    c.request(
        &format!("/{id}/parts"),
        json!({"part":1,"files":[entry("a"),entry("b")]}),
        200,
    )
    .await;
    c.request(&format!("/{id}/seal"), json!({}), 200).await;
    {
        let (_permit, mut tx) = manifest::start_chunk(&c.state, db, &c.tenant, &id)
            .await
            .unwrap();
        manifest::mark(
            &mut tx,
            &c.tenant,
            &id,
            "a",
            "failed",
            Some("fixture"),
            None,
        )
        .await
        .unwrap();
        let pending:(i32,i64)=sqlx::query_as("SELECT failed,(SELECT count(*) FROM bulk_upload_files WHERE tenant_id=$1 AND bulk_id=$2 AND status='failed') FROM bulk_manifests WHERE tenant_id=$1 AND bulk_id=$2")
            .bind(&c.tenant).bind(&id).fetch_one(&mut *tx).await.unwrap();
        assert_eq!(pending, (1, 1));
        // Drop before a second file or commit, as on a lost connection.
    }
    let status = c.request(&format!("/{id}"), Value::Null, 200).await;
    assert_eq!(status["failed"], 0);
    assert_eq!(status["pending"], 2);
    assert_eq!(status["failures"], json!([]));
    let inventory = op_recent_bulk_uploads(&c.state, &c.tenant, 5)
        .await
        .unwrap();
    assert_eq!(inventory[0].bulk_id, id);
    assert_eq!(inventory[0].pending, 2);
}

#[tokio::test]
#[cfg_attr(not(munarium_test_database), ignore = "PostgreSQL required")]
async fn matching_unbound_content_is_still_owed() {
    let c = Client::new(true).await;
    let db = c.state.pg_pool().unwrap();
    let old = c.request("", json!({"files":[entry("docs/a")]}), 200).await;
    let legacy = old["bulk_id"].as_str().unwrap();
    c.request(&format!("/{legacy}/chunk"), chunk("docs/a", "YQ=="), 200)
        .await;
    let book = r#"apiVersion: munarium.ioka.io/v1
kind: Runbook
metadata: { name: archive, version: 1 }
spec:
  collections:
    - name: archive-docs
      shape: doc@1
      accessLevel: 0
      sources: { filenamePrefix: "docs/" }
  retrieval: { topK: 5 }
  models:
    default: { provider: default, tier: fast }
    allowOverrides: [default]
  completion:
    promptTemplate: "Use {context} to answer {query}"
  steps:
    - resolveSources: {}
    - buildIndex: {}
    - verify: {}
    - cutover: { approval: required }
    - retireOld: { keep_versions: 2 }
"#;
    munarium_runbooks::parse_runbook(book).unwrap();
    sqlx::query("INSERT INTO runbooks(tenant_id,runbook_ref,yaml) VALUES($1,'archive@1',$2)")
        .bind(&c.tenant)
        .bind(book)
        .execute(db)
        .await
        .unwrap();
    let id = c.open(1).await;
    c.request(
        &format!("/{id}/parts"),
        json!({"part":1,"files":[entry("docs/a")]}),
        200,
    )
    .await;
    c.request(&format!("/{id}/seal"), json!({}), 200).await;
    assert_eq!(
        c.request(&format!("/{id}/needed"), Value::Null, 200).await["needed"],
        json!(["docs/a"])
    );
    assert_eq!(
        c.request(&format!("/{id}/complete"), json!({}), 200).await["missing_count"],
        1
    );
}

#[test]
fn per_request_and_multipart_limits_are_distinct() {
    use munarium_limits::Limit;
    assert_eq!(Limit::BulkSessionDocuments.default_text(), "1000000");
    assert!(Limit::BulkSessionDocuments.accepts(1_000_000));
    assert!(!Limit::BulkSessionDocuments.accepts(1_000_001));
    let files = vec![serde_json::from_value(entry("a")).unwrap(); 100_001];
    let error = validate_manifest(&files).unwrap_err();
    assert!(
        matches!(error,ApiError::Mesh(KernelError::InvalidInput(text)) if text==Limit::BulkDocuments.refusal(100_000,Some(100_001)))
    );
}

#[tokio::test]
#[cfg_attr(not(munarium_test_database), ignore = "PostgreSQL required")]
async fn header_waiter_leaves_a_connection_for_source_storage() {
    use std::time::Duration;
    let mut cfg = test_config(
        Some(std::env::var("MUNARIUM_TEST_DATABASE_URL").unwrap()),
        AuthMode::Static(vec![]),
        false,
    );
    cfg.db_max_conns = 2;
    cfg.token_secret = Some(uuid::Uuid::new_v4().as_bytes().repeat(2));
    let c = Client {
        state: AppState::new(cfg).await.unwrap(),
        tenant: uuid::Uuid::new_v4().to_string(),
    };
    let db = c.state.pg_pool().unwrap();
    let id = c.open(1).await;
    c.request(
        &format!("/{id}/parts"),
        json!({"part":1,"files":[entry("a")]}),
        200,
    )
    .await;
    c.request(&format!("/{id}/seal"), json!({}), 200).await;
    let status = format!("/{id}");
    let (permit, tx) = manifest::start_chunk(&c.state, db, &c.tenant, &id)
        .await
        .unwrap();
    let waiter = c.request(&status, Value::Null, 200);
    tokio::pin!(waiter);
    assert!(
        tokio::time::timeout(Duration::from_millis(250), &mut waiter)
            .await
            .is_err()
    );
    // Keep polling the status request while the writer asks for the
    // connection it needs for put_source.
    let write = async {
        let access = AccessCtx::unrestricted("loader", &c.tenant);
        let file = serde_json::from_value(chunk("a", "YQ==")["files"][0].clone()).unwrap();
        tokio::time::timeout(
            Duration::from_secs(3),
            ingest_one(&c.state, &access, &[], &file),
        )
        .await
        .expect("status took the last connection needed for ingest")
        .unwrap();
        tx.rollback().await.unwrap();
        drop(permit);
    };
    let ((), answer) = tokio::join!(write, waiter);
    assert_eq!(answer["pending"], 1);
    let retry = c
        .request(&format!("/{id}/chunk"), chunk("a", "YQ=="), 200)
        .await;
    assert_eq!(retry["pending"], 0);
    assert_eq!(retry["skipped_existing"], 1);
}

#[tokio::test]
#[cfg_attr(not(munarium_test_database), ignore = "PostgreSQL required")]
async fn receipt_and_needed_pages_have_independent_cursors_and_completion_caps_samples() {
    let c = Client::new(true).await;
    let id = c.open(1002).await;
    let db = c.state.pg_pool().unwrap();
    // Model a client that sent many small parts, without a thousand HTTP requests.
    sqlx::query(
        "INSERT INTO bulk_manifest_parts (tenant_id,bulk_id,part,entries,digest)
        SELECT $1,$2,i,1,repeat('a',64) FROM generate_series(1,1000) AS i",
    )
    .bind(&c.tenant)
    .bind(&id)
    .execute(db)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO bulk_upload_files (tenant_id,bulk_id,filename,sha256,bytes_len,media_type)
        SELECT $1,$2,i::text,repeat('a',64),1,'text/plain' FROM generate_series(1,1000) AS i",
    )
    .bind(&c.tenant)
    .bind(&id)
    .execute(db)
    .await
    .unwrap();
    sqlx::query(
        "UPDATE bulk_manifests SET received=1000,next_part=1001 WHERE tenant_id=$1 AND bulk_id=$2",
    )
    .bind(&c.tenant)
    .bind(&id)
    .execute(db)
    .await
    .unwrap();
    c.request(
        &format!("/{id}/parts"),
        json!({"part":1001,"files":[entry("x"),entry("y")]}),
        200,
    )
    .await;
    let first = c.request(&format!("/{id}"), Value::Null, 200).await;
    assert_eq!(first["part_sizes"], json!(vec![1; 1000]));
    assert_eq!(first["next_parts_after"], 1000);
    assert_eq!(first["next_part"], 1002);
    let last = c
        .request(&format!("/{id}?parts_after=1000"), Value::Null, 200)
        .await;
    assert_eq!(last["part_sizes"], json!([2]));
    assert!(last["next_parts_after"].is_null());
    c.request(&format!("/{id}/seal"), json!({}), 200).await;
    let page = c.request(&format!("/{id}/needed"), Value::Null, 200).await;
    assert_eq!(page["needed"].as_array().unwrap().len(), 1000);
    let cursor = page["next_after"].as_str().unwrap();
    let tail = c
        .request(&format!("/{id}/needed?after={cursor}"), Value::Null, 200)
        .await;
    assert_eq!(tail["needed"], json!(["x", "y"]));
    let check = c.request(&format!("/{id}/complete"), json!({}), 200).await;
    assert_eq!(check["missing_count"], 1002);
    assert_eq!(check["missing"].as_array().unwrap().len(), 100);
}

#[tokio::test]
#[cfg_attr(not(munarium_test_database), ignore = "PostgreSQL required")]
async fn a_list_in_parts_waits_for_the_last_older_server() {
    let c = Client::new(true).await;
    let pool = c.state.pg_pool().unwrap();
    c.state.fleet.set_environment(&c.tenant);
    sqlx::query(
        "INSERT INTO server_replica_heartbeats(environment_id,replica_id,instance_id,version,plane,replica_count,expires_at)
         VALUES ($1,'r-old','node-7','1.6.0','rest',2,now()+interval '1 hour')",
    )
    .bind(&c.tenant)
    .execute(pool)
    .await
    .unwrap();
    let refused = c.request("/manifest", json!({"total":2}), 400).await;
    let detail = refused["detail"].as_str().unwrap();
    assert!(
        detail.contains("r-old, version 1.6.0") && detail.contains("100000"),
        "{detail}"
    );
    // An instance name can be a host name. Operators find it in the log.
    assert!(!detail.contains("node-7"), "{detail}");
    sqlx::query("DELETE FROM server_replica_heartbeats WHERE environment_id=$1")
        .bind(&c.tenant)
        .execute(pool)
        .await
        .unwrap();
    c.open(2).await;
}

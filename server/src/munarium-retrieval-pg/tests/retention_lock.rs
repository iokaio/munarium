// SPDX-License-Identifier: Apache-2.0
//! The retention lock of migration 0181: one for each transaction and tenant,
//! and no writer or index build passes a denial that has committed.

use std::sync::Arc;
use std::time::Duration;

use munarium_core::sources::{SourceKey, SourceStore};
use munarium_core::{KernelError, Result};
use munarium_retrieval_pg::PgRetrieval;
use munarium_store_pg::sources::PgSourceStore;
use munarium_store_pg::{source_retention, PgStore};
use sqlx::{PgPool, Postgres, Transaction};
use tokio::sync::Notify;
use tokio::time::{sleep, timeout};

/// More than the 12,500 path locks that a default PostgreSQL could not hold.
const DOCUMENTS: i32 = 20_000;

const LONG: Duration = Duration::from_secs(30);

struct Tenant {
    pg: PgRetrieval,
    pool: PgPool,
    name: String,
    collection: String,
}

impl Tenant {
    async fn new() -> Option<Self> {
        let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
            eprintln!("SKIPPED: MUNARIUM_TEST_DATABASE_URL is unset");
            return None;
        };
        let name = format!("retention-lock-{}", uuid::Uuid::new_v4().simple());
        let pool = PgStore::connect(&url, &name).await.unwrap().pool().clone();
        let pg = PgRetrieval::new(pool.clone(), &name);
        let collection = pg
            .ensure_collection("retention-lock", "para", 0, &[], None)
            .await
            .unwrap()
            .id;
        Some(Self {
            pg,
            pool,
            name,
            collection,
        })
    }

    async fn put(&self, path: &str) -> String {
        self.pg
            .put_source("", "text/plain", path, Some("para"), b"Fictional note.")
            .await
            .unwrap()
            .0
    }

    async fn deny(&self, path: &str) {
        timeout(
            LONG,
            source_retention::change(&self.pool, &self.name, path, "deny"),
        )
        .await
        .expect("the denial waits for nothing")
        .unwrap();
    }

    /// The row statement of an upload of the same bytes, as a Server of 1.6
    /// runs it: it locks no path itself.
    async fn upsert_as_uploaded(&self, id: &str) -> Result<()> {
        sqlx::query(
            "INSERT INTO sources (tenant_id, source_id, filename, content_hash,
                                  media_type, blob_uri, storage_backend, bytes_len)
             SELECT tenant_id, source_id, filename, content_hash,
                    media_type, blob_uri, storage_backend, bytes_len
               FROM sources WHERE tenant_id=$1 AND source_id=$2
             ON CONFLICT (tenant_id, source_id) DO UPDATE SET
                 extraction_status=NULL, extraction_method=NULL",
        )
        .bind(&self.name)
        .bind(id)
        .execute(&self.pool)
        .await
        .map(|_| ())
        .map_err(source_retention::storage_or_denied)
    }

    /// The statements with which a Server of 1.6 denies a path.
    async fn deny_as_1_6(&self, tx: &mut Transaction<'_, Postgres>, path: &str) {
        let id = munarium_core::sources::source_id(&self.name, path);
        for statement in [
            "SELECT pg_advisory_xact_lock(hashtextextended('source-retention/' || $1 || '/' || $3, 0))
              WHERE $2::text IS NOT NULL",
            "INSERT INTO source_retention (tenant_id,source_id,path) VALUES ($1,$2,$3) ON CONFLICT DO NOTHING",
            "UPDATE source_retention SET denied=true WHERE tenant_id=$1 AND source_id=$2 AND path=$3",
        ] {
            sqlx::query(statement)
                .bind(&self.name)
                .bind(&id)
                .bind(path)
                .execute(&mut **tx)
                .await
                .unwrap();
        }
    }

    async fn begin(&self) -> (Transaction<'static, Postgres>, i32) {
        let mut tx = self.pool.begin().await.unwrap();
        let pid = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        (tx, pid)
    }

    /// Until another backend waits for a lock of `blocker`.
    async fn waits_for(&self, blocker: i32) {
        timeout(LONG, async {
            while !sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS(SELECT FROM pg_stat_activity WHERE $1 = ANY(pg_blocking_pids(pid)))",
            )
            .bind(blocker)
            .fetch_one(&self.pool)
            .await
            .unwrap()
            {
                sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("nothing waits for the other transaction")
    }
}

fn is_denied(error: &KernelError) -> bool {
    error.to_string().contains(source_retention::DENIED_PREFIX)
}

#[tokio::test]
async fn a_mass_binding_and_a_build_take_no_lock_for_each_document() {
    let Some(t) = Tenant::new().await else { return };
    let seed = t.put("seed").await;
    // A transaction writes one original, so these go in smaller statements.
    for first in (1..=DOCUMENTS).step_by(1000) {
        sqlx::query(
            "INSERT INTO source_blobs (tenant_id, blob_name, bytes)
             SELECT $1, $1 || '/bulk/' || n, convert_to('Fictional note.', 'UTF8')
               FROM generate_series($2::int, $2 + 999) n",
        )
        .bind(&t.name)
        .bind(first)
        .execute(&t.pool)
        .await
        .unwrap();
    }
    sqlx::query(
        "INSERT INTO sources (tenant_id, source_id, filename, content_hash, media_type,
                              shape_ref, blob_uri, storage_backend, bytes_len)
         SELECT s.tenant_id,
                'src-' || substr(encode(sha256(convert_to($1 || '/bulk/' || n, 'UTF8')), 'hex'), 1, 16),
                'bulk/' || n, s.content_hash, s.media_type, s.shape_ref,
                replace(s.blob_uri, '/seed', '/bulk/' || n), s.storage_backend, s.bytes_len
           FROM sources s, generate_series(1, $3) n
          WHERE s.tenant_id=$1 AND s.source_id=$2",
    )
    .bind(&t.name)
    .bind(&seed)
    .bind(DOCUMENTS)
    .execute(&t.pool)
    .await
    .unwrap();
    t.pg.bind_matching_sources(&t.collection, Some("bulk/"), &[])
        .await
        .unwrap();
    let version =
        t.pg.build_collection_index(&t.collection, 2000, 1, false)
            .await
            .unwrap();
    let read: i64 = sqlx::query_scalar(
        "SELECT count(DISTINCT c.source_id) FROM collection_chunks c
           JOIN sources s USING (tenant_id, source_id)
          WHERE c.tenant_id=$1 AND c.index_version_id=$2 AND s.extraction_status='ok'",
    )
    .bind(&t.name)
    .bind(&version.id)
    .fetch_one(&t.pool)
    .await
    .unwrap();
    assert_eq!(read, i64::from(DOCUMENTS));
}

#[tokio::test]
async fn a_denial_waits_for_a_writer_in_flight() {
    let Some(t) = Tenant::new().await else { return };
    for old_server in [false, true] {
        let path = if old_server { "old" } else { "new" };
        let id = t.put(path).await;
        let (mut writer, writer_pid) = t.begin().await;
        sqlx::query(
            "INSERT INTO collection_sources (tenant_id, collection_id, source_id)
             VALUES ($1, $2, $3)",
        )
        .bind(&t.name)
        .bind(&t.collection)
        .bind(&id)
        .execute(&mut *writer)
        .await
        .unwrap();
        let denial = async {
            if old_server {
                let (mut tx, _) = t.begin().await;
                t.deny_as_1_6(&mut tx, path).await;
                tx.commit().await.unwrap();
            } else {
                t.deny(path).await;
            }
        };
        tokio::pin!(denial);
        tokio::select! {
            () = &mut denial => panic!("the denial passed a writer in flight"),
            () = t.waits_for(writer_pid) => {}
        }
        writer.commit().await.unwrap();
        denial.await;
        let late = t.pg.bind_source(&t.collection, &id, None).await;
        assert!(is_denied(&late.unwrap_err()));
    }
}

#[tokio::test]
async fn a_writer_waits_for_a_denial_in_flight_and_is_refused() {
    let Some(t) = Tenant::new().await else { return };
    for old_server in [false, true] {
        let path = if old_server { "old" } else { "new" };
        let id = t.put(path).await;
        let (mut denial, denial_pid) = t.begin().await;
        if old_server {
            t.deny_as_1_6(&mut denial, path).await;
        } else {
            source_retention::change_in(&mut denial, &t.name, path, "deny")
                .await
                .unwrap();
        }
        let writer = t.pg.bind_source(&t.collection, &id, None);
        tokio::pin!(writer);
        tokio::select! {
            _ = &mut writer => panic!("the writer passed a denial in flight"),
            () = t.waits_for(denial_pid) => {}
        }
        denial.commit().await.unwrap();
        assert!(is_denied(&writer.await.unwrap_err()));
    }
}

/// A store that stops the read of one path until the test lets it go on.
struct Paused {
    inner: PgSourceStore,
    path: String,
    reached: Notify,
    release: Notify,
}

impl Paused {
    async fn pause(&self, key: &SourceKey) {
        if key.path == self.path {
            self.reached.notify_one();
            self.release.notified().await;
        }
    }
}

#[async_trait::async_trait]
impl SourceStore for Paused {
    async fn put(&self, key: &SourceKey, media_type: &str, bytes: &[u8]) -> Result<String> {
        self.inner.put(key, media_type, bytes).await
    }
    async fn get(&self, key: &SourceKey) -> Result<Vec<u8>> {
        self.pause(key).await;
        self.inner.get(key).await
    }
    async fn get_bounded(&self, key: &SourceKey, max_bytes: usize) -> Result<Vec<u8>> {
        self.pause(key).await;
        self.inner.get_bounded(key, max_bytes).await
    }
    async fn exists(&self, key: &SourceKey) -> Result<bool> {
        self.inner.exists(key).await
    }
    async fn delete(&self, key: &SourceKey) -> Result<()> {
        self.inner.delete(key).await
    }
    fn backend_id(&self) -> &'static str {
        self.inner.backend_id()
    }
}

/// While a build reads its second source, the first one is uploaded again or
/// denied. Neither waits for the build.
#[tokio::test]
async fn a_build_holds_no_source_while_it_reads() {
    let Some(t) = Tenant::new().await else { return };
    for (case, shape_build, denial) in [
        (0, false, false),
        (1, true, false),
        (2, false, true),
        (3, true, true),
    ] {
        let shape = format!("shape-{case}");
        let collection =
            t.pg.ensure_collection(&shape, "para", 0, &[], None)
                .await
                .unwrap()
                .id;
        let mut sources = Vec::new();
        for name in ["a", "b"] {
            let path = format!("{shape}/{name}");
            let (id, ..) =
                t.pg.put_source("", "text/plain", &path, Some(&shape), path.as_bytes())
                    .await
                    .unwrap();
            if !shape_build {
                t.pg.bind_source(&collection, &id, None).await.unwrap();
            }
            sources.push((id, path));
        }
        // A build reads in the order of the IDs.
        sources.sort();
        let store = Arc::new(Paused {
            inner: PgSourceStore::new(t.pool.clone()),
            path: sources[1].1.clone(),
            reached: Notify::new(),
            release: Notify::new(),
        });
        let pg = PgRetrieval::with_source_store(t.pool.clone(), &t.name, store.clone());
        let build = async {
            if shape_build {
                pg.build_index(&shape, 2000, 1, false).await
            } else {
                pg.build_collection_index(&collection, 2000, 1, false).await
            }
        };
        tokio::pin!(build);
        tokio::select! {
            _ = &mut build => panic!("the build did not read the second source"),
            () = store.reached.notified() => {}
        }
        if denial {
            t.deny(&sources[0].1).await;
        } else {
            timeout(
                LONG,
                t.pg.put_source("", "text/plain", &sources[0].1, Some(&shape), b"New bytes."),
            )
            .await
            .expect("the upload waits for nothing")
            .unwrap();
        }
        store.release.notify_one();
        let built = build.await;
        if denial {
            assert!(is_denied(&built.unwrap_err()));
        } else {
            built.unwrap();
            // The new bytes keep no state of the old ones.
            let states: Vec<Option<String>> = sqlx::query_scalar(
                "SELECT extraction_status FROM sources
                  WHERE tenant_id=$1 AND source_id = ANY($2) ORDER BY source_id",
            )
            .bind(&t.name)
            .bind([&sources[0].0, &sources[1].0])
            .fetch_all(&t.pool)
            .await
            .unwrap();
            assert_eq!(states, [None, Some("ok".into())]);
        }
    }
}

/// A build of 1.6 has no check at its end, so a denial still waits for it.
#[tokio::test]
async fn a_denial_waits_for_a_build_that_does_not_check_at_its_end() {
    let Some(t) = Tenant::new().await else { return };
    let id = t.put("old-build").await;
    let (mut build, build_pid) = t.begin().await;
    sqlx::query("UPDATE sources SET extraction_status='ok' WHERE tenant_id=$1 AND source_id=$2")
        .bind(&t.name)
        .bind(&id)
        .execute(&mut *build)
        .await
        .unwrap();
    let denial = t.deny("old-build");
    tokio::pin!(denial);
    tokio::select! {
        () = &mut denial => panic!("the denial passed the build"),
        () = t.waits_for(build_pid) => {}
    }
    build.commit().await.unwrap();
    denial.await;
}

/// An upload of a source whose row the end of a build holds waits for the
/// build. No denial waits behind that upload, also not of the same path.
#[tokio::test]
async fn an_upload_that_waits_for_a_build_holds_back_no_denial() {
    let Some(t) = Tenant::new().await else { return };
    for old_server in [false, true] {
        let (path, other) = if old_server {
            ("built-old", "other-old")
        } else {
            ("built", "other")
        };
        let id = t.put(path).await;
        t.put(other).await;
        let (mut build, build_pid) = t.begin().await;
        source_retention::build_checks_retention(&mut build)
            .await
            .unwrap();
        sqlx::query(
            "UPDATE sources SET extraction_status='ok' WHERE tenant_id=$1 AND source_id=$2",
        )
        .bind(&t.name)
        .bind(&id)
        .execute(&mut *build)
        .await
        .unwrap();
        let upload = async {
            if old_server {
                t.upsert_as_uploaded(&id).await
            } else {
                t.pg.put_source("", "text/plain", path, Some("para"), b"Fictional note.")
                    .await
                    .map(|_| ())
            }
        };
        tokio::pin!(upload);
        tokio::select! {
            _ = &mut upload => panic!("the upload passed the row of the build"),
            () = t.waits_for(build_pid) => {}
        }
        t.deny(other).await;
        t.deny(path).await;
        build.commit().await.unwrap();
        assert!(is_denied(&upload.await.unwrap_err()));
    }
}

/// A denial holds the path and then takes the tenant. An upload of the same
/// bytes, which has the tenant's lock, must not ask for the path.
#[tokio::test]
async fn an_upload_of_the_same_bytes_does_not_lock_the_path() {
    let Some(t) = Tenant::new().await else { return };
    let id = t.put("same").await;
    sqlx::query("UPDATE sources SET extraction_status='ok' WHERE tenant_id=$1")
        .bind(&t.name)
        .execute(&t.pool)
        .await
        .unwrap();
    let (mut denial, _) = t.begin().await;
    source_retention::lock_source(&mut denial, &t.name, "same")
        .await
        .unwrap();
    timeout(LONG, t.upsert_as_uploaded(&id))
        .await
        .expect("the upload asks for the path")
        .unwrap();
    source_retention::change_in(&mut denial, &t.name, "same", "deny")
        .await
        .unwrap();
    denial.commit().await.unwrap();
}

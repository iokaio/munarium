// SPDX-License-Identifier: Apache-2.0
use munarium_core::sources::{SourceKey, SourceStore};
use munarium_store_pg::{source_retention as retention, PgSourceStore, PgStore};
use std::sync::Arc;

async fn fixture() -> Option<(PgStore, String, SourceKey)> {
    let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
        eprintln!("UNAVAILABLE: source retention requires isolated PostgreSQL");
        return None;
    };
    let tenant = format!("retention-{}", uuid::Uuid::new_v4().simple());
    let store = PgStore::connect(&url, &tenant).await.unwrap();
    let key = SourceKey::new(&tenant, "fictional/original.txt", &"a".repeat(64)).unwrap();
    let bytes = PgSourceStore::new(store.pool().clone());
    let uri = bytes
        .put(&key, "text/plain", b"fictional original")
        .await
        .unwrap();
    sqlx::query("INSERT INTO sources(tenant_id,source_id,filename,content_hash,media_type,blob_uri,storage_backend,bytes_len) VALUES($1,$2,$3,$4,'text/plain',$5,'pg',18)")
        .bind(&tenant).bind(key.source_id()).bind(&key.path).bind(&key.content_hash).bind(uri).execute(store.pool()).await.unwrap();
    Some((store, tenant, key))
}

#[tokio::test]
async fn staged_finish_rechecks_retention_before_replacing_an_original() {
    let Some((store, tenant, mut key)) = fixture().await else {
        return;
    };
    let pool = store.pool();
    let raw = Arc::new(PgSourceStore::new(pool.clone()));
    let guarded = retention::GuardedSources::new(pool.clone(), raw.clone());
    let mut hash = munarium_core::sources::SourceHasher::default();
    hash.update(b"new");
    let munarium_core::sources::SourceDigest::Complete { sha256, .. } = hash.finish(3) else {
        unreachable!()
    };
    key.content_hash = sha256;
    let mut stage = guarded.begin_write(&key, "text/plain", 3, 3).await.unwrap();
    stage.write_chunk("new".into()).await.unwrap();
    let ready = stage.verify().unwrap();
    retention::change(pool, &tenant, &key.path, "deny")
        .await
        .unwrap();
    let error = ready.finish().await.unwrap_err();
    assert!(
        matches!(error, munarium_core::KernelError::InvalidInput(s) if s.starts_with(retention::DENIED_PREFIX))
    );
    assert_eq!(raw.get(&key).await.unwrap(), b"fictional original");
}

#[tokio::test]
async fn retention_hold_shared_ownership_failure_retry_and_restore_replay() {
    let Some((store, tenant, key)) = fixture().await else {
        return;
    };
    let pool = store.pool();
    let raw = Arc::new(PgSourceStore::new(pool.clone()));
    let guarded = retention::GuardedSources::new(pool.clone(), raw.clone());
    retention::change(pool, &tenant, &key.path, "hold")
        .await
        .unwrap();
    assert!(
        guarded.get(&key).await.is_ok(),
        "a hold never denies reading"
    );
    retention::change(pool, &tenant, &key.path, "deny-and-erase-pg-original")
        .await
        .unwrap();
    assert!(guarded.get(&key).await.is_err());
    assert!(guarded.exists(&key).await.is_err());
    assert!(!retention::cleanup_one(pool, &tenant, &key.source_id())
        .await
        .unwrap());
    assert!(raw.exists(&key).await.unwrap());
    retention::change(pool, &tenant, &key.path, "release-hold")
        .await
        .unwrap();
    // Fail the physical delete through a real PostgreSQL foreign key. The
    // transaction must preserve both bytes and pending work, then retry cleanly.
    let table = format!("retention_failure_{}", uuid::Uuid::new_v4().simple());
    sqlx::raw_sql(&format!("CREATE TABLE {table}(tenant_id TEXT,blob_name TEXT,FOREIGN KEY(tenant_id,blob_name) REFERENCES source_blobs(tenant_id,blob_name))")).execute(pool).await.unwrap();
    sqlx::query(&format!("INSERT INTO {table} VALUES ($1,$2)"))
        .bind(&tenant)
        .bind(key.blob_name())
        .execute(pool)
        .await
        .unwrap();
    assert!(retention::cleanup_one(pool, &tenant, &key.source_id())
        .await
        .is_err());
    assert!(raw.exists(&key).await.unwrap());
    let state: String =
        sqlx::query_scalar("SELECT cleanup_state FROM source_retention WHERE tenant_id=$1")
            .bind(&tenant)
            .fetch_one(pool)
            .await
            .unwrap();
    assert_eq!(state, "pending");
    sqlx::raw_sql(&format!("DROP TABLE {table}"))
        .execute(pool)
        .await
        .unwrap();
    assert!(retention::cleanup_one(pool, &tenant, &key.source_id())
        .await
        .unwrap());
    assert!(!raw.exists(&key).await.unwrap());
    assert!(!retention::cleanup_one(pool, &tenant, &key.source_id())
        .await
        .unwrap());
    assert!(retention::change(pool, &tenant, &key.path, "hold")
        .await
        .is_err());
    assert!(
        raw.put(&key, "text/plain", b"resurrection").await.is_err(),
        "the PG trigger closes even an unguarded writer"
    );
    assert!(retention::change(pool, &tenant, "evidence/fixture", "deny")
        .await
        .is_err());

    // Controlled restored-state simulation in this fixture's tenant: an old
    // backup can restore the original if its journal is absent. Reapplying the
    // exported stable path/action restores denial before the instance serves.
    sqlx::query("DELETE FROM source_retention WHERE tenant_id=$1")
        .bind(&tenant)
        .execute(pool)
        .await
        .unwrap();
    raw.put(&key, "text/plain", b"restored original")
        .await
        .unwrap();
    assert!(guarded.get(&key).await.is_ok());
    retention::change(pool, &tenant, &key.path, "deny-and-erase-pg-original")
        .await
        .unwrap();
    assert!(guarded.get(&key).await.is_err());
    assert!(retention::cleanup_one(pool, &tenant, &key.source_id())
        .await
        .unwrap());
    assert!(!raw.exists(&key).await.unwrap());

    let Some((shared_store, shared_tenant, shared_key)) = fixture().await else {
        unreachable!();
    };
    let shared_pool = shared_store.pool();
    for owner in ["first", "second"] {
        sqlx::query(
            "INSERT INTO collection_sources(tenant_id,collection_id,source_id) VALUES($1,$2,$3)",
        )
        .bind(&shared_tenant)
        .bind(owner)
        .bind(shared_key.source_id())
        .execute(shared_pool)
        .await
        .unwrap();
    }
    retention::change(
        shared_pool,
        &shared_tenant,
        &shared_key.path,
        "deny-and-erase-pg-original",
    )
    .await
    .unwrap();
    assert!(
        !retention::cleanup_one(shared_pool, &shared_tenant, &shared_key.source_id())
            .await
            .unwrap()
    );
    let reason: String =
        sqlx::query_scalar("SELECT cleanup_blocked FROM source_retention WHERE tenant_id=$1")
            .bind(&shared_tenant)
            .fetch_one(shared_pool)
            .await
            .unwrap();
    assert_eq!(reason, "shared-source");
    assert!(PgSourceStore::new(shared_pool.clone())
        .exists(&shared_key)
        .await
        .unwrap());
    assert!(
        retention::assert_sources(shared_pool, &tenant, &[shared_key.source_id()])
            .await
            .is_ok(),
        "tenant isolation"
    );
}

#[tokio::test]
async fn retention_hold_cleanup_race_has_one_linearized_outcome() {
    for _ in 0..8 {
        let Some((store, tenant, key)) = fixture().await else {
            return;
        };
        retention::change(
            store.pool(),
            &tenant,
            &key.path,
            "deny-and-erase-pg-original",
        )
        .await
        .unwrap();
        let id = key.source_id();
        let (hold, cleanup) = tokio::join!(
            retention::change(store.pool(), &tenant, &key.path, "hold"),
            retention::cleanup_one(store.pool(), &tenant, &id)
        );
        let cleanup = cleanup.unwrap();
        let exists = PgSourceStore::new(store.pool().clone())
            .exists(&key)
            .await
            .unwrap();
        if hold.is_ok() {
            assert!(!cleanup);
            assert!(exists);
        } else {
            assert!(cleanup);
            assert!(!exists);
        }
    }
}

#[path = "../../../tests/support/process_crash.rs"]
mod harness;

#[test]
fn source_retention_process_recovery() {
    if std::env::var_os("MUNARIUM_TEST_DATABASE_URL").is_none() {
        eprintln!("UNAVAILABLE: isolated PostgreSQL required");
        return;
    }
    for phase in ["denial_committed", "cleanup_committed"] {
        for crash in [false, true] {
            harness::run(
                "source_retention_child",
                "postgres",
                phase,
                crash,
                &format!("p08-source-{}", uuid::Uuid::new_v4().simple()),
            );
        }
    }
}

#[test]
#[ignore = "owned child fixture"]
fn source_retention_child() {
    tokio::runtime::Runtime::new().unwrap().block_on(async {
        tokio::time::timeout(harness::LIMIT, async {
            let tenant=harness::setting("P08_TENANT");
            let store=PgStore::connect(&harness::setting("MUNARIUM_TEST_DATABASE_URL"),&tenant).await.unwrap();
            let key=SourceKey::new(&tenant,"fixture.txt",&"b".repeat(64)).unwrap();
            let raw=Arc::new(PgSourceStore::new(store.pool().clone()));
            let guarded=retention::GuardedSources::new(store.pool().clone(),raw.clone());
            let mode=harness::setting("P08_MODE");
            if mode=="setup" {
                let uri=raw.put(&key,"text/plain",b"fictional original").await.unwrap();
                sqlx::query("INSERT INTO sources(tenant_id,source_id,filename,content_hash,media_type,blob_uri,storage_backend,bytes_len) VALUES($1,$2,$3,$4,'text/plain',$5,'pg',18)")
                    .bind(&tenant).bind(key.source_id()).bind(&key.path).bind(&key.content_hash).bind(uri).execute(store.pool()).await.unwrap();
                return;
            }
            if mode=="write" {
                retention::change(store.pool(),&tenant,&key.path,"deny-and-erase-pg-original").await.unwrap();
                harness::barrier("denial_committed");
                assert!(retention::cleanup_one(store.pool(),&tenant,&key.source_id()).await.unwrap());
                harness::barrier("cleanup_committed");
                std::fs::write(harness::dir().join("reply"), b"completed").unwrap();
                return;
            }
            assert!(guarded.get(&key).await.is_err());
            let completed=harness::setting("P08_PHASE")=="cleanup_committed" || (mode=="recover" && harness::setting("P08_CRASH")=="no");
            assert_eq!(raw.exists(&key).await.unwrap(),!completed);
            if mode=="recover" {
                retention::cleanup_one(store.pool(),&tenant,&key.source_id()).await.unwrap();
                assert!(!raw.exists(&key).await.unwrap());
            }
        }).await.expect("bounded source recovery fixture");
    });
}

#[async_trait::async_trait]
impl munarium_core::sources::SourceReceiver for Recording {
    async fn receive(&mut self, offset: u64, bytes: Vec<u8>) -> munarium_core::Result<()> {
        assert_eq!(offset, self.data.len() as u64);
        assert!(bytes.len() <= munarium_core::sources::SOURCE_WINDOW);
        if let Some((pool, key)) = self.revoke.take() {
            retention::change(&pool, &key.tenant, &key.path, "deny").await?;
        }
        if let Some(signal) = self.pause.take() {
            signal.send(()).unwrap();
            std::future::pending::<()>().await;
        }
        if !self.delay.is_zero() {
            tokio::time::sleep(self.delay).await;
        }
        self.data.extend(bytes);
        Ok(())
    }
}

#[derive(Default)]
struct Recording {
    delay: std::time::Duration,
    data: Vec<u8>,
    revoke: Option<(sqlx::PgPool, SourceKey)>,
    pause: Option<tokio::sync::oneshot::Sender<()>>,
}

#[tokio::test]
async fn originals_stage_before_release_and_recheck_access_after_reading() {
    use munarium_core::sources::{SourceReadError, SOURCE_WINDOW};
    use std::time::Duration;
    use tokio::time::timeout;
    let _serial = ORIGINAL_READS.lock().await;
    let Some((store, _, key)) = fixture().await else {
        return;
    };
    // Both the guard and the reader must work with a single connection.
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .acquire_timeout(Duration::from_secs(2))
        .connect(&std::env::var("MUNARIUM_TEST_DATABASE_URL").unwrap())
        .await
        .unwrap();
    let raw = Arc::new(PgSourceStore::new(pool.clone()));
    let guarded = retention::GuardedSources::new(pool.clone(), raw.clone());
    let small = SourceKey::new(&key.tenant, "small.txt", "small").unwrap();
    let small_data = vec![35; SOURCE_WINDOW * 16];
    raw.put(&small, "text/plain", &small_data).await.unwrap();
    let data = vec![42; small_data.len() + 7];
    let len = data.len() as u64;
    raw.put(&key, "text/plain", &data).await.unwrap();
    let mut stage = Recording::default();
    guarded.read_to(&key, len, &mut stage).await.unwrap();
    assert_eq!(stage.data, data);
    // An unconsumed stage must not keep a connection or a transaction.
    drop(pool.acquire().await.unwrap());
    let mut wrong = Recording::default();
    assert!(matches!(
        raw.read_to(&key, len + 1, &mut wrong).await,
        Err(SourceReadError::Integrity)
    ));
    assert!(wrong.data.is_empty());

    // A different pool holds a transaction grant for all but exactly one
    // small document. The extra seven bytes cannot be staged. Once the
    // waiting read is cancelled, a request at the boundary must still fit.
    let mut other = store.pool().begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock_shared(hashtext('munarium:original-bytes'), $1)")
        .bind((munarium_core::sources::POSTGRES_SOURCE_LIMIT - small_data.len() as u64) as i32)
        .execute(&mut *other)
        .await
        .unwrap();
    {
        let first = raw.read_to(&key, len, &mut wrong);
        tokio::pin!(first);
        assert!(timeout(Duration::from_millis(450), &mut first)
            .await
            .is_err());
        // A later replica cannot pass the first request even though it fits.
        let later = PgSourceStore::new(store.pool().clone());
        let mut queued = Recording::default();
        assert!(timeout(
            Duration::from_millis(450),
            later.read_to(&small, small_data.len() as u64, &mut queued)
        )
        .await
        .is_err());
        assert!(queued.data.is_empty());
    }
    assert!(wrong.data.is_empty());
    // Two cancelled sessions can each spend 5 s idle at the head.
    // Allow scheduling and I/O as well. Admission still has its own 15 s limit.
    let mut quick = Recording::default();
    timeout(
        Duration::from_secs(30),
        raw.read_to(&small, small_data.len() as u64, &mut quick),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(quick.data, small_data);
    other.rollback().await.unwrap();

    // The shared store allows two of four connections to stage. Two reads
    // of the same length must each count against the byte budget.
    let four = sqlx::postgres::PgPoolOptions::new()
        .max_connections(4)
        .connect(&std::env::var("MUNARIUM_TEST_DATABASE_URL").unwrap())
        .await
        .unwrap();
    let parallel = Arc::new(PgSourceStore::new(four.clone()));
    let mut tasks = tokio::task::JoinSet::new();
    for _ in 0..2 {
        let (tx, rx) = tokio::sync::oneshot::channel();
        let parallel = parallel.clone();
        let key = key.clone();
        tasks.spawn(async move {
            let mut slow = Recording {
                pause: Some(tx),
                ..Default::default()
            };
            parallel.read_to(&key, len, &mut slow).await.unwrap();
        });
        timeout(Duration::from_secs(3), rx).await.unwrap().unwrap();
    }
    assert!(timeout(
        Duration::from_millis(450),
        parallel.read_to(&key, len, &mut wrong)
    )
    .await
    .is_err());
    assert!(wrong.data.is_empty());
    let free = timeout(Duration::from_secs(2), async {
        (four.acquire().await.unwrap(), four.acquire().await.unwrap())
    })
    .await
    .unwrap();
    // A different store has local capacity, but one byte too little is
    // left in the shared budget. Equal-size grants must count separately.
    let one_too_many = munarium_core::sources::POSTGRES_SOURCE_LIMIT - 2 * len + 1;
    assert!(timeout(
        Duration::from_millis(450),
        raw.read_to(&key, one_too_many, &mut wrong)
    )
    .await
    .is_err());
    assert!(wrong.data.is_empty());
    drop(free);
    tasks.shutdown().await;
    // Cancelled receivers release both the local allowance and the database grant.
    let mut retry = Recording::default();
    timeout(
        Duration::from_secs(30),
        parallel.read_to(&key, len, &mut retry),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(retry.data, data);

    // A second pool changes durable access after the first slice has arrived.
    // The original check passed, but the result cannot be released.
    let mut held = Recording {
        revoke: Some((store.pool().clone(), key.clone())),
        ..Default::default()
    };
    assert!(matches!(
        guarded.read_to(&key, len, &mut held).await,
        Err(SourceReadError::Store(munarium_core::KernelError::InvalidInput(e)))
            if e.starts_with(retention::DENIED_PREFIX)
    ));
    assert!(held.revoke.is_none());
    drop(pool.acquire().await.unwrap());
}

// Serialize tests that reserve the shared original-byte budget.
static ORIGINAL_READS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[tokio::test]
async fn cancelled_original_read_releases_the_queue_even_if_the_database_socket_stays_open() {
    use munarium_core::sources::POSTGRES_SOURCE_LIMIT;
    use std::time::Duration;
    use tokio::time::timeout;

    let _serial = ORIGINAL_READS.lock().await;
    let Some((store, _, key)) = fixture().await else {
        return;
    };
    let (pool, relay) = relayed_pool().await;
    let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&pool)
        .await
        .unwrap();
    let raw = PgSourceStore::new(pool);
    let mut hold = store.pool().begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock_shared(hashtext('munarium:original-bytes'), $1)")
        .bind(POSTGRES_SOURCE_LIMIT as i32)
        .execute(&mut *hold)
        .await
        .unwrap();
    let mut sink = Recording::default();
    {
        let read = raw.read_to(&key, 18, &mut sink);
        tokio::pin!(read);
        tokio::select! {
            result = &mut read => panic!("unexpected early result {result:?}"),
            result = timeout(Duration::from_secs(30), wait_for_queue(store.pool(), pid)) => result.unwrap(),
        }
    }
    assert!(sink.data.is_empty());
    let _upstream = timeout(Duration::from_secs(30), relay)
        .await
        .unwrap()
        .unwrap();
    hold.rollback().await.unwrap();
    let successor = PgSourceStore::new(store.pool().clone());
    // Allow the 5 s idle timeout plus scheduling and I/O. The 15 s admission deadline still applies.
    timeout(
        Duration::from_secs(30),
        successor.read_to(&key, 18, &mut sink),
    )
    .await
    .expect("cancelled reader kept the queue lock")
    .unwrap();
    assert_eq!(sink.data, b"fictional original");
}

async fn relayed_pool() -> (sqlx::PgPool, tokio::task::JoinHandle<tokio::net::TcpStream>) {
    use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
    use tokio::io::copy;
    use tokio::net::{TcpListener, TcpStream};

    // Keep the upstream socket open after the test reader disconnects.
    let opts: PgConnectOptions = std::env::var("MUNARIUM_TEST_DATABASE_URL")
        .unwrap()
        .parse()
        .unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let local = listener.local_addr().unwrap();
    let client = opts.clone().host("127.0.0.1").port(local.port());
    let relay = tokio::spawn(async move {
        let (mut downstream, _) = listener.accept().await.unwrap();
        let mut upstream = TcpStream::connect((opts.get_host(), opts.get_port()))
            .await
            .unwrap();
        {
            let (mut input, mut output) = downstream.split();
            let (mut replies, mut requests) = upstream.split();
            tokio::select! {
                _ = copy(&mut input, &mut requests) => {},
                _ = copy(&mut replies, &mut output) => {},
            }
        }
        upstream
    });
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .connect_with(client)
        .await
        .unwrap();
    (pool, relay)
}

async fn wait_for_queue(pool: &sqlx::PgPool, pid: i32) {
    use std::time::Duration;
    use tokio::time::sleep;
    loop {
        let granted: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM pg_locks WHERE pid=$1 AND locktype='advisory'
               AND granted AND mode='ExclusiveLock' AND objsubid=1
               AND ((classid::bigint << 32) | objid::bigint) = hashtextextended('munarium:original-read', 0))",
        )
        .bind(pid)
        .fetch_one(pool)
        .await
        .unwrap();
        if granted {
            break;
        }
        sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test]
async fn admission_honors_shorter_idle_limits_and_staging_has_its_own_budget() {
    use munarium_core::sources::{SourceReadError, POSTGRES_SOURCE_LIMIT};
    use std::time::Duration;
    use tokio::time::{sleep, timeout};

    let _serial = ORIGINAL_READS.lock().await;
    let Some((store, _, key)) = fixture().await else {
        return;
    };
    for close_socket in [false, true] {
        let (pool, relay) = relayed_pool().await;
        if !close_socket {
            sqlx::query("SET idle_in_transaction_session_timeout = '500ms'")
                .execute(&pool)
                .await
                .unwrap();
        }
        let raw = PgSourceStore::new(pool.clone());
        let mut hold = store.pool().begin().await.unwrap();
        sqlx::query("SELECT pg_advisory_xact_lock_shared(hashtext('munarium:original-bytes'), $1)")
            .bind(POSTGRES_SOURCE_LIMIT as i32)
            .execute(&mut *hold)
            .await
            .unwrap();
        let mut sink = Recording::default();
        {
            let read = raw.read_to(&key, 18, &mut sink);
            tokio::pin!(read);
            let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
                .fetch_one(&pool)
                .await
                .unwrap();
            tokio::select! {
                result = &mut read => panic!("unexpected early result {result:?}"),
                result = timeout(Duration::from_secs(30), wait_for_queue(store.pool(), pid)) => result.unwrap(),
            }
            if close_socket {
                // No SQLSTATE reaches the waiting reader.
                relay.abort();
                let _ = relay.await;
            } else {
                // Stop polling this request. The operator's 500 ms must still apply.
                sleep(Duration::from_secs(1)).await;
            }
            hold.rollback().await.unwrap();
            assert!(matches!(read.await, Err(SourceReadError::Busy)));
        }
        assert!(sink.data.is_empty());
    }

    // Check the same backend after the transaction commits. A stronger
    // operator limit must survive, as must a disabled or longer one.
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect(&std::env::var("MUNARIUM_TEST_DATABASE_URL").unwrap())
        .await
        .unwrap();
    let normal = PgSourceStore::new(pool.clone());
    for setting in [0, 500, 30000] {
        let pid: i32 = sqlx::query_scalar(
            "SELECT pg_backend_pid(), set_config('idle_in_transaction_session_timeout', $1, false)",
        )
        .bind(setting.to_string())
        .fetch_one(&pool)
        .await
        .unwrap();
        // With the default setting the last window may take over 5 s to stage.
        let mut sink = Recording {
            delay: if setting == 0 {
                Duration::from_millis(5500)
            } else {
                Duration::ZERO
            },
            ..Recording::default()
        };
        normal.read_to(&key, 18, &mut sink).await.unwrap();
        assert_eq!(sink.data, b"fictional original");
        let after: (i32, i32) = sqlx::query_as(
            "SELECT pg_backend_pid(), setting::int FROM pg_settings
             WHERE name='idle_in_transaction_session_timeout'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(after, (pid, setting));
        if setting == 500 {
            // PostgreSQL ends this session after the last row, before commit.
            let mut stalled = Recording {
                delay: Duration::from_secs(1),
                ..Recording::default()
            };
            assert!(matches!(
                normal.read_to(&key, 18, &mut stalled).await,
                Err(SourceReadError::StageTimeout)
            ));
        }
    }
}

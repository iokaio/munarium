// SPDX-License-Identifier: Apache-2.0
//! Offline rehearsal only. No AppState, migrations, serving switch or deletion.
mod catalog;
mod config;
use config::Request;
use munarium_core::sources::{SourceKey, SourceStore};
use munarium_store_objects::ObjectSourceStore;
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use std::{sync::Arc, time::Duration};
use tokio::{task::JoinSet, time::Instant};
use uuid::Uuid;

type Result<T> = std::result::Result<T, &'static str>;

pub(crate) async fn run(args: &[String]) -> i32 {
    let Some(req) = Request::parse(args) else {
        eprintln!("originals copy|verify --isolated yes --move UUID --parallelism N --memory-bytes N --bytes-per-second N\nOnly on an offline catalog copy with exclusive stores. Requires migration 0155. No switch or deletion.");
        return 2;
    };
    match execute(req).await {
        Ok(()) => 0,
        Err(reason) => {
            eprintln!("originals stopped: {reason}");
            1
        }
    }
}

struct Pass {
    id: Uuid,
    pass: Uuid,
    pool: PgPool,
    copy: bool,
    source: Arc<dyn SourceStore>,
    target: ObjectSourceStore,
}

async fn execute(req: Request) -> Result<()> {
    let url = crate::settings::DATABASE_URL.text();
    if crate::settings::STORE.text() != "postgres"
        || url == crate::settings::UNSET
        || url.trim().is_empty()
    {
        return Err("set MUNARIUM_STORE=postgres and MUNARIUM_DATABASE_URL");
    }
    let pool = munarium_store_pg::session::pool_options()
        .connect(&url)
        .await
        .map_err(|_| "database unavailable")?;
    let (source, from) = config::source(&pool)?;
    let (target, to) = config::target()?;
    rehearse(req, pool, source, target, from, to).await
}

async fn rehearse(
    req: Request,
    pool: PgPool,
    source: Arc<dyn SourceStore>,
    target: ObjectSourceStore,
    from: String,
    to: String,
) -> Result<()> {
    catalog::isolated(&pool).await?;
    // One transaction-scoped lock per catalog. Receipts commit separately
    // so a lost process cannot lose a successful or uncertain PUT.
    let mut lock = pool.begin().await.map_err(|_| "database unavailable")?;
    sqlx::query("LOCK TABLE original_moves IN SHARE UPDATE EXCLUSIVE MODE NOWAIT")
        .execute(&mut *lock)
        .await
        .map_err(|_| "another move is active or migration 0155 is missing")?;
    sqlx::query("LOCK TABLE sources, source_blobs, source_retention, evidence_artifacts, evidence_grants IN SHARE MODE NOWAIT")
        .execute(&mut *lock).await.map_err(|_|"catalog in use")?;
    let pass = Arc::new(Pass {
        id: req.id,
        pass: Uuid::new_v4(),
        copy: req.copy,
        pool,
        source,
        target,
    });
    let work = compare(&pass, &req, from, to);
    tokio::pin!(work);
    let ok = loop {
        tokio::select! {
            result=&mut work=>break result?,
            _=tokio::time::sleep(Duration::from_secs(10))=>{
                sqlx::query("SELECT 1").execute(&mut *lock).await.map_err(|_|"catalog lock lost")?;
            }
        }
    };
    sqlx::query("UPDATE original_moves SET phase=$2,updated_at=now() WHERE move_id=$1")
        .bind(req.id)
        .bind(if ok { "verified" } else { "blocked" })
        .execute(&mut *lock)
        .await
        .map_err(|_| "catalog lock lost")?;
    lock.commit().await.map_err(|_| "lock release failed")?;
    if ok {
        println!("isolated comparison verified");
        Ok(())
    } else {
        Err("comparison blocked")
    }
}

async fn compare(pass: &Arc<Pass>, req: &Request, from: String, to: String) -> Result<bool> {
    let marker = pass.initialize(from, to).await?;
    let mut totals = pass.walk(req).await?;
    let extras = std::sync::atomic::AtomicI64::new(0);
    pass.target
        .visit_move_keys(|batch| {
            let sum = &extras;
            let p = &pass;
            async move {
                match p.extra(batch).await {
                    Ok(n) => {
                        sum.fetch_add(n, std::sync::atomic::Ordering::Relaxed);
                        true
                    }
                    Err(_) => false,
                }
            }
        })
        .await
        .map_err(|_| "destination listing failed")?;
    let extras = extras.into_inner();
    pass.target
        .check_move_target(&marker, false)
        .await
        .map_err(|_| "marker changed")?;
    catalog::isolated(&pass.pool).await?;
    let (open, purge, unverified) = pass.outstanding().await?;
    totals.denied = sqlx::query_scalar(
        "SELECT count(*) FROM source_retention WHERE denied AND cleanup_state<>'completed'",
    )
    .fetch_one(&pass.pool)
    .await
    .map_err(|_| "denial count unavailable")?;
    let expired: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM evidence_artifacts WHERE purged_at IS NULL
        AND NOT legal_hold AND expires_at<=statement_timestamp())",
    )
    .fetch_one(&pass.pool)
    .await
    .map_err(|_| "expiry count unavailable")?;
    let ok = totals.failed == 0
        && totals.denied == 0
        && !expired
        && extras == 0
        && unverified == 0
        && purge == 0;
    println!("{} extra_keys={extras} open_locations={open} purge_pending={purge} unverified_locations={unverified} old_store_removal=forbidden",totals.line());
    Ok(ok)
}

#[derive(sqlx::FromRow)]
struct Item {
    tenant: String,
    id: String,
    kind: String,
    path: String,
    media: String,
    len: i64,
    hash: String,
    backend: String,
    denied: bool,
    held: bool,
    purged: bool,
    expired: bool,
    pending: bool,
    spent: bool,
}
impl Item {
    fn key(&self, backend: &str) -> Result<SourceKey> {
        let key =
            SourceKey::new(&self.tenant, &self.path, &self.hash).map_err(|_| "invalid key")?;
        let name = key.blob_name();
        if self.hash.len() != 64
            || !self.hash.bytes().all(|b| b.is_ascii_hexdigit())
            || (self.kind == "source"
                && (self.id != key.source_id() || self.path.starts_with("evidence/")))
            || (self.kind == "evidence" && self.path != format!("evidence/{}", self.id))
            || name.len() > 1024
            || (backend == "gcs"
                && name
                    .rsplit_once('#')
                    .is_some_and(|(_, n)| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())))
        {
            return Err("invalid revision or unsupported key");
        }
        Ok(key)
    }
    fn matches(&self, bytes: &[u8]) -> bool {
        bytes.len() as i64 == self.len && format!("{:x}", Sha256::digest(bytes)) == self.hash
    }
}

impl Pass {
    async fn one(&self, item: &Item) -> Result<&'static str> {
        if item.backend != self.source.backend_id() {
            return Err("different source backend");
        }
        let key = item.key(self.target.backend_id())?;
        let cap = usize::try_from(item.len).map_err(|_| "invalid length")?;
        if item.pending
            && !self
                .source
                .exists(&key)
                .await
                .map_err(|_| "cannot inspect staged upload")?
        {
            if item.spent || item.held {
                return Err("missing staged bytes");
            }
            return Ok("unstaged");
        }
        let bytes = self
            .source
            .get_bounded(&key, cap)
            .await
            .map_err(|_| "source read failed")?;
        if !item.matches(&bytes) {
            return Err("source revision mismatch");
        }
        let present = self
            .target
            .exists(&key)
            .await
            .map_err(|_| "cannot inspect destination")?;
        let same = if present {
            match self
                .target
                .digest(&key)
                .await
                .map_err(|_| "destination read failed")?
            {
                munarium_core::sources::SourceDigest::Complete { bytes_len, sha256 } => {
                    bytes_len == item.len as u64 && sha256 == item.hash
                }
                _ => return Err("incomplete destination read"),
            }
        } else {
            false
        };
        if self.copy {
            self.intent(item).await?;
            if !same {
                self.target
                    .put(&key, &item.media, &bytes)
                    .await
                    .map_err(|_| "write uncertain")?;
                drop(bytes);
                let check = self
                    .target
                    .get_bounded(&key, cap)
                    .await
                    .map_err(|_| "readback failed")?;
                if !item.matches(&check) {
                    return Err("readback mismatch");
                }
            }
        } else if !same {
            return Err("missing or inconsistent destination");
        }
        self.receipt(item).await?;
        Ok(if same { "matched" } else { "copied" })
    }

    async fn walk(self: &Arc<Self>, req: &Request) -> Result<Totals> {
        let mut totals = Totals::default();
        let mut tasks = JoinSet::new();
        let mut used = 0;
        let mut next = Instant::now();
        for kind in ["source", "evidence"] {
            let mut after = (String::new(), String::new());
            loop {
                let page = self.page(kind, &after).await?;
                let Some(last) = page.last() else { break };
                after = (last.tenant.clone(), last.id.clone());
                for item in page {
                    totals.held += u64::from(item.held);
                    if item.purged {
                        totals.purged += 1;
                        continue;
                    }
                    if item.denied {
                        totals.denied += 1;
                        continue;
                    }
                    if item.expired && !item.held {
                        totals.expired += 1;
                        continue;
                    }
                    let len = item.len as u64;
                    let Some(cost) = len.checked_mul(2).filter(|&c| c <= req.memory) else {
                        totals.failure(&item, "invalid length or memory budget too small");
                        continue;
                    };
                    while tasks.len() >= req.jobs || cost > req.memory - used {
                        used -= totals.finish(&mut tasks).await?;
                    }
                    tokio::time::sleep_until(next).await;
                    let wait = Duration::try_from_secs_f64(len as f64 / req.rate as f64)
                        .map_err(|_| "invalid rate")?;
                    next = Instant::now()
                        .checked_add(wait)
                        .ok_or("rate interval too long")?;
                    used += cost;
                    let p = self.clone();
                    tasks.spawn(async move {
                        let result = p.one(&item).await;
                        (item, result, cost)
                    });
                }
                eprintln!("{}", totals.line());
            }
        }
        while !tasks.is_empty() {
            totals.finish(&mut tasks).await?;
        }
        Ok(totals)
    }
}

#[derive(Default)]
struct Totals {
    copied: u64,
    matched: u64,
    bytes: u128,
    held: u64,
    denied: i64,
    purged: u64,
    expired: u64,
    unstaged: u64,
    failed: u64,
}
type Jobs = JoinSet<(Item, Result<&'static str>, u64)>;
impl Totals {
    fn line(&self) -> String {
        format!("copied={} matched={} verified_bytes={} held={} denied={} purged={} expired={} unstaged={} failed={}",
         self.copied,self.matched,self.bytes,self.held,self.denied,self.purged,self.expired,self.unstaged,self.failed)
    }
    fn failure(&mut self, item: &Item, why: &str) {
        self.failed += 1;
        if self.failed <= 20 {
            let id: String = item
                .id
                .chars()
                .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
                .take(64)
                .collect();
            eprintln!("{} {id}: {why}", item.kind)
        }
    }
    async fn finish(&mut self, tasks: &mut Jobs) -> Result<u64> {
        let (item, result, cost) = tasks
            .join_next()
            .await
            .ok_or("missing task")?
            .map_err(|_| "copy interrupted")?;
        match result {
            Err(e) => self.failure(&item, e),
            Ok("unstaged") => self.unstaged += 1,
            Ok(what) => {
                self.bytes += item.len as u128;
                if what == "copied" {
                    self.copied += 1
                } else {
                    self.matched += 1
                }
            }
        }
        Ok(cost)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    #[cfg_attr(not(munarium_test_database), ignore = "PostgreSQL required")]
    async fn copy_resume_verify_and_retain_both_locations() {
        let (_db, cfg) = crate::datastore_jobs::drain_tests::isolated_postgres()
            .await
            .unwrap();
        let db = munarium_store_pg::PgStore::connect(cfg.database_url.as_deref().unwrap(), "demo")
            .await
            .unwrap();
        let pool = db.pool();
        let source = Arc::new(munarium_store_pg::PgSourceStore::new(pool.clone()));
        let dir = tempfile::tempdir().unwrap();
        let dest = || ObjectSourceStore::local(dir.path().to_str().unwrap()).unwrap();
        let id = Uuid::new_v4();
        let request = |copy| Request {
            copy,
            id,
            jobs: 2,
            memory: 64,
            rate: 1000,
        };
        let run = |copy| {
            rehearse(
                request(copy),
                pool.clone(),
                source.clone(),
                dest(),
                "pg".into(),
                "test".into(),
            )
        };
        let bytes = b"hello";
        let hash = format!("{:x}", Sha256::digest(bytes));
        let key = SourceKey::new("demo", "document", &hash).unwrap();
        source.put(&key, "text/plain", bytes).await.unwrap();
        sqlx::query("INSERT INTO sources(tenant_id,source_id,filename,content_hash,media_type,blob_uri,storage_backend,bytes_len)
          VALUES('demo',$1,'document',$2,'text/plain','pg:test','pg',5)").bind(key.source_id()).bind(&hash).execute(pool).await.unwrap();
        let staged = SourceKey::new("demo", "evidence/ev-1", &hash).unwrap();
        source.put(&staged, "text/plain", bytes).await.unwrap();
        sqlx::query("INSERT INTO evidence_artifacts(tenant_id,evidence_id,state,manifest,domain_key,logical_result_hash,
            artifact_hash,bytes_len,media_type,kind,access_level,blob_path)
            VALUES('demo','ev-1','pending','{}','a','b',$1,5,'text/plain','text',0,'evidence/ev-1')")
            .bind(format!("sha256:{hash}")).execute(pool).await.unwrap();
        run(true).await.unwrap();
        assert_eq!(dest().get_bounded(&staged, 5).await.unwrap(), bytes);
        dest().put(&key, "text/plain", b"wrong").await.unwrap();
        assert!(run(false).await.is_err());
        run(true).await.unwrap();
        run(false).await.unwrap();
        let extra = SourceKey::new("demo", "extra", &hash).unwrap();
        dest().put(&extra, "text/plain", bytes).await.unwrap();
        assert!(run(false).await.is_err());
        assert!(dest().exists(&extra).await.unwrap());
        sqlx::query(
            "INSERT INTO source_retention(tenant_id,source_id,path,denied,cleanup_state)
            VALUES('demo',$1,'document',true,'pending')",
        )
        .bind(key.source_id())
        .execute(pool)
        .await
        .unwrap();
        assert!(
            !munarium_store_pg::source_retention::cleanup_one(pool, "demo", &key.source_id())
                .await
                .unwrap()
        );
        assert!(
            munarium_store_pg::evidence::move_purge_pending(pool, "demo", "ev-1")
                .await
                .unwrap()
        );
        for sql in [
            "UPDATE source_retention SET cleanup_state='completed' WHERE tenant_id='demo'",
            "UPDATE evidence_artifacts SET state='purged',purged_at=now() WHERE tenant_id='demo'",
        ] {
            let e = sqlx::query(sql).execute(pool).await.unwrap_err();
            assert_eq!(
                e.as_database_error().unwrap().code().as_deref(),
                Some("23514")
            );
        }
        assert_eq!(source.get_bounded(&key, 5).await.unwrap(), bytes);
        assert_eq!(dest().get_bounded(&key, 5).await.unwrap(), bytes);
        pool.close().await;
    }
}

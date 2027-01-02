// SPDX-License-Identifier: Apache-2.0
//! Live moves use a short renewable command lease. A lease may lapse
//! without releasing the write pause or forgetting cleanup obligations.
use super::*;
use crate::config::{SourceStoreConfig as Config, StoreKind};
use munarium_store_pg::{original_switch as db, PgSourceStore};
use std::path::Path;

pub(crate) fn identity(config: &Config) -> String {
    let name = match config {
        Config::Pg => return "pg".into(),
        Config::Mem => return "mem".into(),
        Config::File { root } => {
            let path = std::fs::canonicalize(root).unwrap_or_else(|_| root.into());
            return format!(
                "file:{:x}",
                Sha256::digest(path.as_os_str().as_encoded_bytes())
            );
        }
        Config::Azure {
            account,
            container,
            endpoint,
            ..
        } => format!(
            "az\0{}\0{account}\0{container}",
            endpoint
                .as_deref()
                .unwrap_or(&format!("https://{account}.blob.core.windows.net"))
                .trim_end_matches('/')
        ),
        Config::S3 {
            endpoint,
            region,
            bucket,
            ..
        } => format!(
            "s3\0{}\0{region}\0{bucket}",
            endpoint
                .as_deref()
                .unwrap_or(&format!("https://s3.{region}.amazonaws.com"))
                .trim_end_matches('/')
        ),
        Config::Gcs { bucket, .. } => format!("gcs\0{bucket}"),
    };
    format!("{:x}", Sha256::digest(name))
}

pub(crate) fn advertise(state: &crate::state::AppState, caps: &mut Vec<String>) {
    caps.push("original-switch-v1".into());
    caps.push(format!(
        "original-store-{}",
        state.source_store().store_identity()
    ));
    if matches!(
        crate::settings::DATASTORE_ARTIFACT_STORE.text().as_str(),
        "s3" | "az" | "gcs"
    ) {
        caps.push("original-cloud-index".into());
    }
}

pub(crate) async fn verify_start(
    state: &crate::state::AppState,
    pool: &PgPool,
) -> munarium_core::Result<()> {
    let check = async {
        let active = state.source_store().store_identity();
        if active != "pg" {
            if let Some(marker) = db::required_marker(pool, active).await? {
                open(&state.config.source_store, pool)?
                    .marker(&marker, false)
                    .await?;
            }
        }
        Ok::<(), &'static str>(())
    };
    tokio::time::timeout(Duration::from_secs(15), check)
        .await
        .unwrap_or(Err("original marker timeout"))
        .map_err(|e| munarium_core::KernelError::Storage(e.into()))
}

pub(super) enum Destination {
    Objects(ObjectSourceStore),
    Pg(PgSourceStore),
}
impl std::ops::Deref for Destination {
    type Target = dyn SourceStore;
    fn deref(&self) -> &Self::Target {
        match self {
            Self::Objects(s) => s,
            Self::Pg(s) => s,
        }
    }
}
impl Destination {
    pub(super) async fn marker(&self, marker: &str, initialize: bool) -> Result<()> {
        if let Self::Objects(s) = self {
            s.check_move_target(marker, initialize)
                .await
                .map_err(|_| "destination not empty or marker mismatch")?;
        }
        Ok(())
    }
    pub(super) async fn extras(&self, c: &Catalog) -> Result<i64> {
        let Self::Objects(s) = self else {
            return db::pg_conflicts(c, false).await;
        };
        let count = &std::sync::atomic::AtomicI64::new(0);
        let seen = &std::sync::atomic::AtomicI64::new(0);
        use std::sync::atomic::Ordering::Relaxed;
        s.visit_move_keys(|keys| async move {
            match c.extra(keys).await {
                Ok((n, verified)) => {
                    seen.fetch_add(verified, Relaxed);
                    count.fetch_add(n, Relaxed);
                    true
                }
                Err(_) => false,
            }
        })
        .await
        .map_err(|_| "destination listing failed")?;
        let n = count.load(Relaxed);
        if seen.load(Relaxed) != db::verified_count(c).await? {
            return Err("destination listing and verified paths differ");
        }
        Ok(n)
    }
    pub(super) async fn write(
        &self,
        c: &Catalog,
        item: &Item,
        key: &SourceKey,
        bytes: &[u8],
    ) -> Result<()> {
        match self {
            Self::Objects(s) => s
                .put(key, &item.media, bytes)
                .await
                .map(|_| ())
                .map_err(|_| "destination write failed"),
            Self::Pg(_) if bytes.len() as u64 > munarium_core::sources::POSTGRES_SOURCE_LIMIT => {
                Err("PostgreSQL keeps originals of at most 256 MiB")
            }
            Self::Pg(_) => db::put_pg(c, item, bytes).await,
        }
    }
}

pub(super) fn open(config: &Config, pool: &PgPool) -> Result<Destination> {
    match config {
        Config::Pg => Ok(Destination::Pg(PgSourceStore::new(pool.clone()))),
        Config::Mem => Err("memory storage cannot move"),
        _ => Ok(Destination::Objects(
            crate::state::build_object_store(config)
                .map_err(|_| "cannot open original store")?
                .with_move_identity(identity(config)),
        )),
    }
}

async fn prove(c: &Catalog, root: Option<&str>) -> Result<()> {
    if let Some(path) = root {
        crate::replica_fleet::mount::require(
            &c.pool,
            Path::new(path),
            munarium_store_pg::fleet::UNCONFIRMED_SECS,
        )
        .await?;
    }
    Ok(())
}

const USAGE:&str="originals live copy|prepare|finish|rollback|reopen --move UUID --older-writers-fenced yes --recovery-seconds N --parallelism N --memory-bytes N --bytes-per-second N [--target-root PATH]";
const WARNING:&str="After writes resume, changed PostgreSQL paths prevent reversal to PostgreSQL until the old rows are retired. Use a fresh file root or object container instead.";

pub(super) async fn execute(args: &[String]) -> Result<()> {
    let (command, args) = args.split_first().ok_or(USAGE)?;
    if !matches!(
        command.as_str(),
        "copy" | "prepare" | "finish" | "rollback" | "reopen"
    ) {
        return Err(USAGE);
    }
    let mut flags = crate::replica_fleet::flags(args).map_err(|_| USAGE)?;
    if flags.remove("older-writers-fenced").as_deref() != Some("yes") {
        return Err(USAGE);
    }
    let recovery: i64 = flags
        .remove("recovery-seconds")
        .and_then(|n| n.parse().ok())
        .filter(|n| *n > 0)
        .ok_or(USAGE)?;
    let dest_root = flags.remove("target-root");
    let mut options = vec!["copy".into(), "--isolated".into(), "yes".into()];
    for (k, v) in flags {
        options.extend([format!("--{k}"), v]);
    }
    let req = Request::parse(&options).ok_or(USAGE)?;
    let pool = connect(connections(req.jobs)?).await?;
    let config = crate::config::source_store_from_env(StoreKind::Postgres)
        .map_err(|_| "invalid source store settings")?;
    let root = match &config {
        Config::File { root } => Some(root.as_str()),
        _ => None,
    };
    let source = open(&config, &pool)?;
    let target = match (
        crate::settings::MOVE_STORE.text().as_str(),
        dest_root.as_ref(),
    ) {
        ("pg", None) => open(&Config::Pg, &pool)?,
        ("file", Some(path)) if !path.is_empty() => {
            open(&Config::File { root: path.clone() }, &pool)?
        }
        ("az" | "s3" | "gcs", None) => {
            let (s, id) = config::target()?;
            Destination::Objects(s.with_move_identity(id))
        }
        _ => {
            return Err(
                "set MUNARIUM_MOVE_STORE and supply --target-root only for a file destination",
            )
        }
    };
    let from = source.store_identity().to_owned();
    let to = target.store_identity().to_owned();
    let stores = db::Stores {
        from: &from,
        to: &to,
        source: source.backend_id(),
        target: target.backend_id(),
        recovery,
    };
    let source: Arc<dyn SourceStore> = match source {
        Destination::Objects(s) => Arc::new(s),
        Destination::Pg(s) => Arc::new(s),
    };
    let p = Arc::new(Pass {
        source,
        target,
        live: true,
        db: Catalog {
            pool,
            id: req.id,
            pass: Uuid::new_v4(),
            copy: true,
        },
    });
    let movement = Movement {
        p,
        req,
        stores,
        config: &config,
        root,
        dest_root: dest_root.as_deref(),
    };
    movement.run(command).await
}

struct Movement<'a> {
    p: Arc<Pass>,
    req: Request,
    stores: db::Stores<'a>,
    config: &'a Config,
    root: Option<&'a str>,
    dest_root: Option<&'a str>,
}

impl Movement<'_> {
    async fn run(&self, command: &str) -> Result<()> {
        let c = &self.p.db;
        let root = if command == "finish" {
            self.dest_root
        } else {
            self.root
        };
        prove(c, root).await?;
        let phase = db::claim(c, &self.stores, command).await?;
        let renew = async {
            loop {
                tokio::time::sleep(Duration::from_secs(10)).await;
                if let Err(e) = tokio::time::timeout(Duration::from_secs(20), db::renew(c))
                    .await
                    .unwrap_or(Err("lease renewal timed out"))
                {
                    break Err(e);
                }
            }
        };
        let result = tokio::select! {
            r=self.work(command,&phase)=>r,
            r=renew=>r,
        };
        let released = db::release(c).await;
        result.and(released)
    }

    async fn work(&self, command: &str, phase: &str) -> Result<()> {
        let c = &self.p.db;
        let stores = &self.stores;
        db::ready(c).await?;
        if command == "reopen" {
            return db::cleanup::reopen(c, stores.from).await;
        }
        if command == "rollback" {
            let partial = matches!(phase, "forward" | "rollback");
            db::stage(
                c,
                stores.from,
                if partial { "rollback" } else { "cancelling" },
            )
            .await?;
            if partial {
                self.reconcile(true).await?;
            }
            prove(c, self.root).await?;
            return db::resume(c, stores.from, true).await;
        }
        let (marker, init) = c
            .initialize(stores.from.into(), stores.assignment(c.id))
            .await?;
        if command == "finish" {
            self.p.target.marker(&marker, false).await?;
            db::stage(c, stores.to, "forward").await?;
            self.reconcile(false).await?;
            prove(c, self.dest_root).await?;
            self.p.target.marker(&marker, false).await?;
            println!("{WARNING}");
            return db::resume(c, stores.to, false).await;
        }
        if matches!(self.p.target, Destination::Pg(_)) {
            let n = db::pg_conflicts(c, true).await?;
            println!("postgres_conflicting_paths={n}");
            if n > 0 {
                return Err("use a fresh file root or object container, or retire the old PostgreSQL rows first");
            }
        }
        self.p.target.marker(&marker, init).await?;
        if init
            && crate::settings::values::EVIDENCE_PURGE_INTERVAL_SECS
                .read()
                .map_err(|_| "invalid cleanup interval")?
                > 0
        {
            self.sweep().await?;
        }
        c.initialized().await?;
        if command == "prepare" {
            self.interrupted().await?;
        }
        let totals = self.p.walk(&self.req).await?;
        let report = Catalog {
            id: c.id,
            pass: c.id,
            copy: false,
            pool: c.pool.clone(),
        };
        let (open, purge, unverified) = report.outstanding().await?;
        let (denied, expired) = catalog::blockers(&c.pool).await?;
        let (remaining, bytes) = db::remaining(&report).await?;
        println!("{} remaining_paths={remaining} remaining_bytes={bytes} open_locations={open} unverified_locations={unverified} purge_pending={purge} open_denials={denied} expired_evidence={expired} old_store_removal=forbidden",totals.line());
        if totals.failed != 0 {
            return Err("copy incomplete, repeat when writers have drained");
        }
        if command == "copy" {
            return Ok(());
        }
        let extras = self.p.target.extras(&report).await?;
        println!("extra_keys={extras}");
        status(&c.pool).await?;
        if unverified != 0 || extras != 0 || remaining != 0 {
            return Err("comparison blocked, keep the pause or roll back");
        }
        prove(c, self.root).await?;
        self.p.target.marker(&marker, false).await?;
        db::stage(c, stores.from, "prepared").await?;
        println!("Verified pair ready for rolling restart. Keep writes paused. {WARNING}");
        Ok(())
    }

    async fn reconcile(&self, rollback: bool) -> Result<()> {
        let c = &self.p.db;
        let original = open(self.config, &c.pool)?;
        if original.store_identity() != self.stores.from {
            return Err("source configuration changed");
        }
        let dest = if rollback { &original } else { &self.p.target };
        let mut after = (String::new(), String::new());
        loop {
            let page = c.page("source", &after, self.stores.source).await?;
            let Some(last) = page.last() else {
                return Ok(());
            };
            after = (last.tenant.clone(), last.id.clone());
            let mut changes = Vec::new();
            for item in &page {
                if item.denied || item.purged {
                    continue;
                }
                let key = item.key(dest.backend_id())?;
                let uri = match dest {
                    Destination::Pg(_) => format!("pg://source_blobs/{}", key.blob_name()),
                    Destination::Objects(s) => s.recorded_uri(&key),
                };
                changes.push((item, uri));
            }
            db::reconcile(c, &changes, dest.backend_id()).await?;
        }
    }
}

pub(super) async fn status(pool: &PgPool) -> Result<()> {
    for (prior, replacement, store, open) in
        munarium_store_pg::original_restore::abandoned_targets(pool).await?
    {
        println!("abandoned={prior} replacement={replacement} location=target store={store} outstanding={open}");
    }
    println!(
        "unresolved_losses={}",
        munarium_store_pg::original_restore::losses(pool).await?
    );
    if let Some(v) = db::cleanup::report(pool).await? {
        println!("phase={} denied_skipped={} denied_held={} expired_copied={} held={} open_purge_requests={}",
            v.phase,v.denied,v.denied_held,v.expired_copied,v.held,v.requests);
        let mut after = (String::new(), String::new());
        let (mut erasures, mut owner) = (0u64, 0u64);
        loop {
            let rows = munarium_store_pg::original_retirement::pending(pool, &after).await?;
            if rows.is_empty() {
                break;
            }
            for (tenant, id, pending, external) in rows {
                if pending {
                    erasures += 1
                } else {
                    owner += 1
                }
                println!(
                    "{}",
                    serde_json::json!({"tenant_id":tenant,"denied_source":id,"pg_erasure_pending":pending,"outstanding_external_stores":external})
                );
                after = (tenant, id);
            }
        }
        println!("pending_pg_erasure={erasures} denied_without_pg_request={owner}");
        if v.denied_held > 0 {
            println!("A denied original on hold can be the only copy. Release the hold if authorized or keep the old store.");
        }
    }
    Ok(())
}

impl Movement<'_> {
    async fn sweep(&self) -> Result<()> {
        use munarium_core::evidence::EvidenceStore;
        use munarium_store_pg::original_writers;
        let at = chrono::Utc::now().to_rfc3339();
        let c = &self.p.db;
        let pool = &c.pool;
        let evidence = munarium_store_pg::PgEvidenceStore::new(pool.clone());
        let mut after = (String::new(), String::new());
        loop {
            let page = db::cleanup::due(c, &at, &after).await?;
            if page.is_empty() {
                return Ok(());
            }
            for (tenant, id, path, hash) in page {
                let key = SourceKey::new(&tenant, &path, &hash).map_err(|_| "bad evidence path")?;
                if path != format!("evidence/{id}") {
                    return Err("unexpected evidence path");
                }
                let source = &self.p.source;
                original_writers::run(Some(pool), async {
                    original_writers::before_io(Some(pool), &key, source.store_identity()).await?;
                    if db::cleanup::still_due(pool, &tenant, &id, &hash).await? {
                        source.delete(&key).await?;
                        evidence.mark_purged(&tenant, &id, &at).await?;
                    }
                    Ok::<(), munarium_core::KernelError>(())
                })
                .await
                .map_err(|_| "ordinary evidence cleanup failed before copy")?;
                after = (tenant, id);
            }
        }
    }

    async fn interrupted(&self) -> Result<()> {
        let c = &self.p.db;
        let mut after = (String::new(), String::new());
        let mut blocked = false;
        loop {
            let page = db::cleanup::interrupted(c, &after).await?;
            if page.is_empty() {
                break;
            }
            for (tenant, id, path, hash, request_move) in page {
                if path != format!("evidence/{id}") {
                    return Err("unexpected evidence path");
                }
                let key = SourceKey::new(&tenant, &path, &hash).map_err(|_| "bad evidence path")?;
                let result = match request_move {
                    Some(other) if other != c.id => {
                        Err("retire the inactive copy of the earlier move first")
                    }
                    Some(_) => db::cleanup::cancel_copy(c, &key, &id, &*self.p.target).await,
                    None => Err("destination clear, awaiting repeated authorized DELETE"),
                };
                eprintln!(
                    "{}",
                    serde_json::json!({"tenant":tenant,"evidence_id":id,
                    "request_move": request_move,"unfinished_copy":result.err().unwrap_or("destination clear")})
                );
                after = (tenant, id);
                blocked = true;
            }
        }
        if blocked {
            return Err("after confirming destination clear, run live reopen, repeat authorized DELETE or ordinary cleanup, then pause and prepare again");
        }
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::replica_fleet::{beat, join, sign_off};
    use crate::state::AppState;
    use munarium_store_pg::original_writers::{control, Action};

    #[tokio::test]
    #[cfg_attr(not(munarium_test_database), ignore = "PostgreSQL required")]
    async fn an_earlier_postgres_original_can_be_erased_after_return() {
        completed_copy("source", false).await;
    }

    #[tokio::test]
    #[cfg_attr(not(munarium_test_database), ignore = "PostgreSQL required")]
    async fn a_postgres_target_can_be_erased_after_late_denial() {
        completed_copy("target", false).await;
    }

    #[tokio::test]
    #[cfg_attr(not(munarium_test_database), ignore = "PostgreSQL required")]
    async fn a_stale_cleanup_cannot_erase_a_readable_replacement() {
        completed_copy("target", true).await;
    }

    async fn completed_copy(location: &str, replace: bool) {
        use munarium_store_pg::source_retention::{change, cleanup_one};
        let (_db, mut cfg) = crate::datastore_jobs::drain_tests::isolated_postgres()
            .await
            .unwrap();
        cfg.source_store = Config::Pg;
        let a = AppState::new(cfg).await.unwrap();
        let pool = a.pg_pool().unwrap();
        let hash = format!("{:x}", Sha256::digest(b"hello"));
        let key = SourceKey::new("demo", "private", &hash).unwrap();
        let sid = key.source_id();
        let store = PgSourceStore::new(pool.clone());
        store.put(&key, "text/plain", b"hello").await.unwrap();
        sqlx::query("INSERT INTO sources(tenant_id,source_id,filename,content_hash,media_type,blob_uri,storage_backend,bytes_len)
            VALUES('demo',$1,'private',$2,'text/plain','file:private','file',5)")
            .bind(&sid).bind(&hash).execute(pool).await.unwrap();
        change(pool, "demo", "private", "deny").await.unwrap();
        let request = || change(pool, "demo", "private", "deny-and-erase-pg-original");
        let cleanup = || cleanup_one(pool, "demo", &sid);
        let id = Uuid::new_v4();
        let (from, to) = if location == "source" {
            ("pg", "file")
        } else {
            ("file", "pg")
        };
        sqlx::query(
            "INSERT INTO original_moves(move_id,source_identity,target_identity) VALUES($1,$2,$3)",
        )
        .bind(id)
        .bind(from)
        .bind(to)
        .execute(pool)
        .await
        .unwrap();
        sqlx::query("INSERT INTO original_switches(move_id,source_backend,target_backend,phase,recovery_seconds,closed_at)
            VALUES($1,$2,$3,'active',3600,now())").bind(id).bind(from).bind(to).execute(pool).await.unwrap();
        sqlx::query("UPDATE original_write_gate SET active_store='pg'")
            .execute(pool)
            .await
            .unwrap();
        assert!(request().await.is_err());
        sqlx::query("INSERT INTO original_move_locations(move_id,tenant_id,kind,object_id,location,path,bytes_len,sha256,media_type,ordinary_cleanup_at)
            VALUES($1,'demo','source',$2,$3,'private',5,$4,'text/plain',now())")
            .bind(id).bind(&sid).bind(location).bind(&hash).execute(pool).await.unwrap();
        request().await.unwrap();
        if replace {
            // Model a restored catalog in which the old denial no longer
            // exists. A delayed cleanup knows only the old tenant and ID.
            sqlx::query("DELETE FROM source_retention WHERE tenant_id='demo' AND source_id=$1")
                .bind(&sid)
                .execute(pool)
                .await
                .unwrap();
            let hash = format!("{:x}", Sha256::digest(b"new"));
            let new = SourceKey::new("demo", "private", &hash).unwrap();
            store.put(&new, "text/plain", b"new").await.unwrap();
            sqlx::query("UPDATE sources SET storage_backend='pg',blob_uri='pg:new',content_hash=$2,bytes_len=3
                WHERE tenant_id='demo' AND source_id=$1").bind(&sid).bind(&hash).execute(pool).await.unwrap();
            assert!(!cleanup().await.unwrap());
            assert_eq!(store.get_bounded(&new, 3).await.unwrap(), b"new");
            return;
        }
        sqlx::query("UPDATE original_write_gate SET active_store='file'")
            .execute(pool)
            .await
            .unwrap();
        let state = || munarium_store_pg::source_retention::state_of(pool, "demo", "private");
        let before = state().await.unwrap().updated_at;
        assert!(!cleanup().await.unwrap());
        let blocked = state().await.unwrap();
        assert!(blocked.updated_at > before);
        assert_eq!(
            blocked.cleanup_blocked.as_deref(),
            Some("move-cleanup-pending")
        );
        assert!(store.exists(&key).await.unwrap());
        if location == "source" {
            // A later move retired these bytes while files were active.
            sqlx::query("DELETE FROM source_blobs WHERE tenant_id='demo' AND blob_name=$1")
                .bind(key.blob_name())
                .execute(pool)
                .await
                .unwrap();
            sqlx::query("UPDATE original_move_locations SET retired_at=now(),ordinary_cleanup_at=NULL WHERE move_id=$1")
                .bind(id).execute(pool).await.unwrap();
        } else {
            sqlx::query("UPDATE original_write_gate SET active_store='pg'")
                .execute(pool)
                .await
                .unwrap();
        }
        assert!(cleanup().await.unwrap());
        assert_eq!(state().await.unwrap().cleanup_state, "completed");
        assert!(!store.exists(&key).await.unwrap());
    }

    #[tokio::test]
    #[cfg_attr(not(munarium_test_database), ignore = "PostgreSQL required")]
    async fn a_postgres_retry_replaces_only_its_own_created_row() {
        use munarium_store_pg::original_writers;
        let (_db, mut cfg) = crate::datastore_jobs::drain_tests::isolated_postgres()
            .await
            .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_str().unwrap();
        cfg.source_store = Config::File { root: root.into() };
        let a = AppState::new(cfg.clone()).await.unwrap();
        join(&a).await.unwrap();
        beat(&a).await.unwrap();
        let pool = a.pg_pool().unwrap();
        let dest = PgSourceStore::new(pool.clone());
        let id = Uuid::new_v4();
        let movement = Movement {
            p: Arc::new(Pass {
                db: Catalog {
                    pool: pool.clone(),
                    id,
                    pass: Uuid::new_v4(),
                    copy: true,
                },
                live: true,
                source: a.source_store().clone(),
                target: open(&Config::Pg, pool).unwrap(),
            }),
            req: Request {
                id,
                jobs: 1,
                memory: 64,
                rate: 1000,
                copy: true,
            },
            stores: db::Stores {
                from: a.source_store().store_identity(),
                to: "pg",
                source: "file",
                target: "pg",
                recovery: 3600,
            },
            root: Some(root),
            dest_root: None,
            config: &cfg.source_store,
        };
        let upload = |path: &'static str, bytes: &'static [u8]| {
            let source = a.source_store();
            async move {
                let hash = format!("{:x}", Sha256::digest(bytes));
                let key = SourceKey::new("demo", path, &hash).unwrap();
                original_writers::run(Some(pool),async{
                    original_writers::before_io(Some(pool),&key,source.store_identity()).await?;
                    source.put(&key,"text/plain",bytes).await?;
                    sqlx::query("INSERT INTO sources(tenant_id,source_id,filename,content_hash,media_type,blob_uri,storage_backend,bytes_len)
                      VALUES('demo',$1,$2,$3,'text/plain','file:test','file',5)
                      ON CONFLICT(tenant_id,source_id) DO UPDATE SET content_hash=excluded.content_hash")
                        .bind(key.source_id()).bind(path).bind(hash).execute(pool).await.unwrap();
                    Ok::<_,munarium_core::KernelError>(())
                }).await.unwrap();
                key
            }
        };
        let existing = upload("old", b"first").await;
        dest.put(&existing, "text/plain", b"first").await.unwrap();
        upload("new", b"first").await;
        movement.run("copy").await.unwrap();
        let changed = upload("new", b"later").await;
        let c = &movement.p.db;
        assert_eq!(db::pg_conflicts(c, false).await.unwrap(), 1);
        movement.run("copy").await.unwrap();
        assert_eq!(dest.get_bounded(&changed, 5).await.unwrap(), b"later");
        upload("old", b"later").await;
        assert_eq!(db::pg_conflicts(c, true).await.unwrap(), 1);
        assert!(movement.run("copy").await.is_err());
        assert_eq!(dest.get_bounded(&existing, 5).await.unwrap(), b"first");
        upload("old", b"first").await;
        control(pool, Action::Pause(id)).await.unwrap();
        movement.run("prepare").await.unwrap();
        sign_off(&a).await;
    }
    #[test]
    fn endpoint_defaults_are_the_same_on_both_sides() {
        let azure = |account: &str, endpoint: Option<&str>| {
            identity(&Config::Azure {
                account: account.into(),
                container: "data".into(),
                endpoint: endpoint.map(String::from),
                auth: crate::config::BlobAuthConfig::ManagedIdentity { client_id: None },
            })
        };
        let s3 = |region: &str, bucket: &str, endpoint: Option<&str>| {
            identity(&Config::S3 {
                bucket: bucket.into(),
                region: region.into(),
                endpoint: endpoint.map(String::from),
                force_path_style: false,
                access_key_id: None,
                secret_access_key: None,
            })
        };
        assert_eq!(
            azure("example", None),
            azure("example", Some("https://example.blob.core.windows.net/"))
        );
        assert_ne!(azure("example", None), azure("different", None));
        assert_eq!(
            s3("us-east-1", "a", None),
            s3(
                "us-east-1",
                "a",
                Some("https://s3.us-east-1.amazonaws.com/")
            )
        );
        assert_ne!(s3("us-east-1", "a", None), s3("us-east-1", "b", None));
        assert_ne!(s3("us-east-1", "a", None), s3("eu-west-1", "a", None));
    }

    #[tokio::test]
    #[cfg_attr(not(munarium_test_database), ignore = "PostgreSQL required")]
    async fn a_verified_pair_is_readable_only_during_a_drained_rollout() {
        exercise(Outcome::Finish).await;
    }
    #[tokio::test]
    #[cfg_attr(not(munarium_test_database), ignore = "PostgreSQL required")]
    async fn rollback_restores_the_original_after_interrupted_reconciliation() {
        exercise(Outcome::Rollback).await;
    }
    #[tokio::test]
    #[cfg_attr(not(munarium_test_database), ignore = "PostgreSQL required")]
    async fn abandonment_preserves_erasure_of_a_late_denial() {
        exercise(Outcome::Abandon).await;
    }

    enum Outcome {
        Finish,
        Rollback,
        Abandon,
    }

    async fn exercise(outcome: Outcome) {
        let (_db, mut cfg) = crate::datastore_jobs::drain_tests::isolated_postgres()
            .await
            .unwrap();
        cfg.source_store = Config::Pg;
        let a = AppState::new(cfg.clone()).await.unwrap();
        join(&a).await.unwrap();
        let pool = a.pg_pool().unwrap();
        let source = Arc::new(PgSourceStore::new(pool.clone()));
        let bytes = b"hello";
        let hash = format!("{:x}", Sha256::digest(bytes));
        let key = SourceKey::new("demo", "document", &hash).unwrap();
        source.put(&key, "text/plain", bytes).await.unwrap();
        sqlx::query("INSERT INTO sources(tenant_id,source_id,filename,content_hash,media_type,blob_uri,storage_backend,bytes_len)
            VALUES('demo',$1,'document',$2,'text/plain','pg:test','pg',5)")
            .bind(key.source_id()).bind(&hash).execute(pool).await.unwrap();
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_str().unwrap();
        let target_config = Config::File { root: root.into() };
        let target = open(&target_config, pool).unwrap();
        let to = target.store_identity().to_owned();
        let id = Uuid::new_v4();
        let movement = Movement {
            p: Arc::new(Pass {
                db: Catalog {
                    pool: pool.clone(),
                    id,
                    pass: Uuid::new_v4(),
                    copy: true,
                },
                live: true,
                source: source.clone(),
                target,
            }),
            req: Request {
                id,
                jobs: 1,
                memory: 64,
                rate: 1000,
                copy: true,
            },
            stores: db::Stores {
                from: "pg",
                to: &to,
                source: "pg",
                target: "file",
                recovery: 3600,
            },
            root: None,
            dest_root: Some(root),
            config: &Config::Pg,
        };
        let returning = SourceKey::new("demo", "returning", &hash).unwrap();
        if !matches!(outcome, Outcome::Finish) {
            source.put(&returning, "text/plain", bytes).await.unwrap();
            sqlx::query("INSERT INTO sources(tenant_id,source_id,filename,content_hash,media_type,blob_uri,storage_backend,bytes_len)
                VALUES('demo',$1,'returning',$2,'text/plain','pg:returning','pg',5)")
                .bind(returning.source_id()).bind(&hash).execute(pool).await.unwrap();
        }
        let denied = SourceKey::new("demo", "withdrawn", &hash).unwrap();
        source.put(&denied, "text/plain", bytes).await.unwrap();
        sqlx::query("INSERT INTO sources(tenant_id,source_id,filename,content_hash,media_type,blob_uri,storage_backend,bytes_len)
            VALUES('demo',$1,'withdrawn',$2,'text/plain','pg:withdrawn','pg',5)")
            .bind(denied.source_id()).bind(&hash).execute(pool).await.unwrap();
        sqlx::query("INSERT INTO source_retention(tenant_id,source_id,path,denied,hold) VALUES('demo',$1,'withdrawn',true,true)")
            .bind(denied.source_id()).execute(pool).await.unwrap();
        let add = |name: &'static str, held: bool, expired: bool| {
            let hash = &hash;
            let source = &source;
            async move {
                let path = format!("evidence/{name}");
                let k = SourceKey::new("demo", &path, hash).unwrap();
                source.put(&k, "text/plain", bytes).await.unwrap();
                let mut m = crate::evidence_routes::tests::manifest(0, &[]);
                m["tenant"] = "demo".into();
                m["bytes_len"] = 5.into();
                m["artifact_hash"] = format!("sha256:{hash}").into();
                sqlx::query("INSERT INTO evidence_artifacts(tenant_id,evidence_id,state,manifest,domain_key,logical_result_hash,
                    artifact_hash,bytes_len,media_type,kind,access_level,blob_path,legal_hold,expires_at)
                    VALUES('demo',$1,'committed',$2,$1,'b',$3,5,'text/plain','table',0,$4,$5,
                       CASE WHEN $6 THEN now()-interval '2 days' END)")
                    .bind(name).bind(m).bind(format!("sha256:{hash}")).bind(&path).bind(held).bind(expired).execute(pool).await.unwrap();
                k
            }
        };
        let expired = add("expired", false, true).await;
        let held = add("held", true, true).await;
        movement.run("copy").await.unwrap();
        assert_eq!(db::pg_conflicts(&movement.p.db, false).await.unwrap(), 0);
        let interrupted = add("retry", false, false).await;
        let c = &movement.p.db;
        db::claim(c, &movement.stores, "copy").await.unwrap();
        let items = c
            .page("evidence", &(String::new(), String::new()), "pg")
            .await
            .unwrap();
        db::begin_item(c, items.iter().find(|e| e.id == "retry").unwrap())
            .await
            .unwrap();
        // Denial between PUT and publication retains both obligations.
        let late = SourceKey::new("demo", "late", &hash).unwrap();
        source.put(&late, "text/plain", bytes).await.unwrap();
        sqlx::query("INSERT INTO sources(tenant_id,source_id,filename,content_hash,media_type,blob_uri,storage_backend,bytes_len)
            VALUES('demo',$1,'late',$2,'text/plain','pg:late','pg',5)")
            .bind(late.source_id()).bind(&hash).execute(pool).await.unwrap();
        let originals = c
            .page("source", &(String::new(), String::new()), "pg")
            .await
            .unwrap();
        let item = originals.iter().find(|i| i.path == "late").unwrap();
        db::begin_item(c, item).await.unwrap();
        movement
            .p
            .target
            .write(c, item, &late, bytes)
            .await
            .unwrap();
        sqlx::query("INSERT INTO source_retention(tenant_id,source_id,path,denied,hold) VALUES('demo',$1,'late',true,false)")
            .bind(late.source_id()).execute(pool).await.unwrap();
        db::release(c).await.unwrap();
        assert!(
            matches!(crate::evidence_api::op_purge(&a,"demo","retry").await,
            Err(crate::error::ApiError::Custom(e)) if e.slug=="evidence-delete-retry")
        );
        assert_eq!(db::retry_count(pool).await.unwrap(), 1);
        control(pool, Action::Pause(id)).await.unwrap();
        assert!(movement.run("prepare").await.is_err());
        assert!(source.exists(&interrupted).await.unwrap());
        assert!(movement.run("prepare").await.is_err());
        assert!(!movement.p.target.exists(&interrupted).await.unwrap());
        assert_eq!(db::retry_count(pool).await.unwrap(), 1);
        movement.run("reopen").await.unwrap();
        assert!(crate::evidence_api::op_purge(&a, "demo", "retry")
            .await
            .unwrap());
        assert_eq!(db::retry_count(pool).await.unwrap(), 0);
        assert!(!source.exists(&interrupted).await.unwrap());
        assert!(movement.run("prepare").await.is_err());
        let sid = key.source_id();
        let paired = || db::paired(pool, "demo", &sid, &hash, &to);
        assert!(!paired().await.unwrap());
        assert_eq!(
            control(pool, Action::Pause(id)).await.unwrap(),
            (Some(id), 0)
        );
        movement.run("prepare").await.unwrap();
        assert!(paired().await.unwrap());
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM original_move_locations
            WHERE move_id=$1 AND tenant_id='demo' AND kind='source' AND object_id=$2
              AND retired_at IS NULL AND verified_pass IS NULL"
            )
            .bind(id)
            .bind(late.source_id())
            .fetch_one(pool)
            .await
            .unwrap(),
            2
        );
        assert!(movement.p.target.exists(&late).await.unwrap());
        assert!(control(pool, Action::Resume(id)).await.is_err());
        assert!(movement.run("finish").await.is_err());
        cfg.source_store = target_config;
        let b = AppState::new(cfg).await.unwrap();
        join(&b).await.unwrap();
        beat(&b).await.unwrap();
        sign_off(&a).await;
        beat(&b).await.unwrap();
        if !matches!(outcome, Outcome::Finish) {
            use munarium_store_pg::source_retention::{change, cleanup_one};
            db::claim(c, &movement.stores, "finish").await.unwrap();
            db::stage(c, &to, "forward").await.unwrap();
            movement.reconcile(false).await.unwrap();
            db::release(c).await.unwrap();
            change(pool, "demo", "returning", "deny").await.unwrap();
            let request = || change(pool, "demo", "returning", "deny-and-erase-pg-original");
            assert!(request().await.is_err());
            sign_off(&b).await;
            if matches!(outcome, Outcome::Abandon) {
                let recovery = Catalog {
                    id: Uuid::new_v4(),
                    pass: Uuid::new_v4(),
                    pool: pool.clone(),
                    copy: false,
                };
                super::super::restore::abandon_to_pg(&recovery, id)
                    .await
                    .unwrap();
                control(pool, Action::Resume(recovery.id)).await.unwrap();
                join(&a).await.unwrap();
            } else {
                join(&a).await.unwrap();
                movement.run("rollback").await.unwrap();
            }
            use munarium_store_pg::original_retirement::{Proof, Retirement};
            let previous = Retirement {
                id,
                location: "target".into(),
                inactive: to.clone(),
                actor: "operator".into(),
                whole: false,
                expected_active: "pg".into(),
                minimum_seconds: 0.0,
            };
            let rid = returning.source_id();
            let entry = previous.find(pool, "demo", "source", &rid).await.unwrap();
            assert_eq!(
                previous.close(pool, &entry, Proof::Inspect, None).await,
                Err("no authorized erasure of a denied source")
            );
            request().await.unwrap();
            let state = munarium_store_pg::source_retention::state_of(pool, "demo", "returning")
                .await
                .unwrap();
            assert!(state.cleanup_blocked.unwrap().contains(&to));
            let pending = munarium_store_pg::original_retirement::pending(
                pool,
                &(String::new(), String::new()),
            )
            .await
            .unwrap();
            assert!(pending
                .iter()
                .any(|(_, s, p, stores)| s == &rid && *p && stores.contains(&to)));
            assert!(!cleanup_one(pool, "demo", &returning.source_id())
                .await
                .unwrap());
            assert!(source.exists(&returning).await.unwrap());
            movement.p.target.delete(&returning).await.unwrap();
            assert!(!movement.p.target.exists(&returning).await.unwrap());
            previous
                .close(pool, &entry, Proof::Absent, None)
                .await
                .unwrap();
            assert!(cleanup_one(pool, "demo", &rid).await.unwrap());
            assert!(!source.exists(&returning).await.unwrap());
            assert_eq!(source.get_bounded(&key, 5).await.unwrap(), bytes);
            assert_eq!(control(pool, Action::Status).await.unwrap(), (None, 0));
            assert_eq!(
                c.page("source", &(String::new(), String::new()), "pg")
                    .await
                    .unwrap()
                    .iter()
                    .find(|i| i.id == sid)
                    .unwrap()
                    .backend,
                "pg"
            );
            sign_off(&a).await;
            return;
        }
        movement.run("finish").await.unwrap();
        assert!(!b.source_store().exists(&denied).await.unwrap());
        assert!(source.exists(&denied).await.unwrap());
        for artifact in [&expired, &held] {
            assert_eq!(
                b.source_store().get_bounded(artifact, 5).await.unwrap(),
                bytes
            );
        }
        assert!(
            matches!(crate::evidence_api::op_purge(&b,"demo","held").await,
            Err(crate::error::ApiError::Custom(e)) if e.slug=="evidence-on-hold")
        );
        let report = db::cleanup::report(pool).await.unwrap().unwrap();
        assert_eq!((report.denied_held, report.expired_copied), (1, 2));
        assert_eq!(source.get_bounded(&key, 5).await.unwrap(), bytes);
        // Simulate a conflicting revision in the former PostgreSQL store.
        // The comparison must preserve it and leave the active file intact.
        sqlx::query(
            "UPDATE source_blobs SET bytes=$1 WHERE tenant_id='demo' AND blob_name='demo/document'",
        )
        .bind(b"other".as_slice())
        .execute(pool)
        .await
        .unwrap();
        assert_eq!(db::pg_conflicts(c, false).await.unwrap(), 1);
        assert!(!paired().await.unwrap());
        assert_eq!(control(pool, Action::Status).await.unwrap(), (None, 0));
        assert_eq!(b.source_store().get_bounded(&key, 5).await.unwrap(), bytes);
        assert_eq!(source.get_bounded(&key, 5).await.unwrap(), b"other");
        assert!(join(&a).await.is_err());
        sign_off(&b).await;
    }

    #[tokio::test]
    #[cfg_attr(not(munarium_test_database), ignore = "PostgreSQL required")]
    async fn retirement_refuses_the_active_copy_and_a_new_hold_before_handing_cleanup_back() {
        use munarium_store_pg::original_retirement::{Proof, Retirement};
        let (_db, mut cfg) = crate::datastore_jobs::drain_tests::isolated_postgres()
            .await
            .unwrap();
        cfg.source_store = Config::Pg;
        let a = AppState::new(cfg).await.unwrap();
        join(&a).await.unwrap();
        let pool = a.pg_pool().unwrap();
        let id = Uuid::new_v4();
        let hash = format!("{:x}", Sha256::digest(b"hello"));
        let key = SourceKey::new("demo", "private", &hash).unwrap();
        let sid = key.source_id();
        a.source_store()
            .put(&key, "text/plain", b"hello")
            .await
            .unwrap();
        sqlx::query("INSERT INTO sources(tenant_id,source_id,filename,content_hash,media_type,blob_uri,storage_backend,bytes_len)
          VALUES('demo',$1,'private',$2,'text/plain','pg:test','pg',5)")
            .bind(&sid).bind(&hash).execute(pool).await.unwrap();
        sqlx::query(
            "INSERT INTO source_retention(tenant_id,source_id,path,denied,cleanup_state)
            VALUES('demo',$1,'private',true,'pending')",
        )
        .bind(&sid)
        .execute(pool)
        .await
        .unwrap();
        sqlx::query("INSERT INTO original_moves(move_id,source_identity,target_identity) VALUES($1,'inactive','pg')")
            .bind(id).execute(pool).await.unwrap();
        sqlx::query("INSERT INTO original_switches(move_id,source_backend,target_backend,phase,recovery_seconds,closed_at)
            VALUES($1,'file','pg','active',3600,now())").bind(id).execute(pool).await.unwrap();
        sqlx::query("UPDATE original_write_gate SET active_store='pg'")
            .execute(pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO original_move_locations(move_id,tenant_id,kind,object_id,location,path,bytes_len,sha256,media_type)
            SELECT $1,'demo','source',$2,l,'private',5,$3,'text/plain' FROM unnest(ARRAY['source','target']) l")
            .bind(id).bind(&sid).bind(&hash).execute(pool).await.unwrap();
        let cleanup = || munarium_store_pg::source_retention::cleanup_one(pool, "demo", &sid);
        assert!(!cleanup().await.unwrap());
        let active = Retirement {
            id,
            location: "target".into(),
            inactive: "pg".into(),
            actor: "test".into(),
            whole: false,
            expected_active: "pg".into(),
            minimum_seconds: 0.0,
        };
        let e = active.find(pool, "demo", "source", &sid).await.unwrap();
        assert!(active.close(pool, &e, Proof::Postgres, None).await.is_err());
        let previous = Retirement {
            id,
            location: "source".into(),
            inactive: "inactive".into(),
            actor: "test".into(),
            whole: false,
            expected_active: "pg".into(),
            minimum_seconds: 0.0,
        };
        let e = previous.find(pool, "demo", "source", &sid).await.unwrap();
        let hold = |value: bool| {
            sqlx::query(
                "UPDATE source_retention SET hold=$1 WHERE tenant_id='demo' AND source_id=$2",
            )
            .bind(value)
            .bind(&sid)
            .execute(pool)
        };
        hold(true).await.unwrap();
        assert!(previous.close(pool, &e, Proof::Absent, None).await.is_err());
        hold(false).await.unwrap();
        assert!(previous
            .close(pool, &e, Proof::Declared, None)
            .await
            .is_err());
        previous.close(pool, &e, Proof::Absent, None).await.unwrap();
        assert!(a.source_store().exists(&key).await.unwrap());
        assert!(cleanup().await.unwrap());
        assert!(!a.source_store().exists(&key).await.unwrap());
        let handed: bool = sqlx::query_scalar(
            "SELECT ordinary_cleanup_at IS NOT NULL AND retired_at IS NULL
            FROM original_move_locations WHERE move_id=$1 AND location='target'",
        )
        .bind(id)
        .fetch_one(pool)
        .await
        .unwrap();
        assert!(handed);
        sign_off(&a).await;
    }

    #[tokio::test]
    #[cfg_attr(not(munarium_test_database), ignore = "PostgreSQL required")]
    async fn an_unverified_external_copy_must_be_absent_before_postgres_cleanup() {
        use munarium_store_pg::original_retirement::{Proof, Retirement};
        let (_db, mut cfg) = crate::datastore_jobs::drain_tests::isolated_postgres()
            .await
            .unwrap();
        let root = tempfile::tempdir().unwrap();
        cfg.source_store = Config::File {
            root: root.path().to_str().unwrap().to_owned(),
        };
        let active = identity(&cfg.source_store);
        let a = AppState::new(cfg).await.unwrap();
        join(&a).await.unwrap();
        beat(&a).await.unwrap();
        let pool = a.pg_pool().unwrap();
        let id = Uuid::new_v4();
        let hash = format!("{:x}", Sha256::digest(b"hello"));
        let key = SourceKey::new("demo", "partial", &hash).unwrap();
        let sid = key.source_id();
        let source = PgSourceStore::new(pool.clone());
        source.put(&key, "text/plain", b"hello").await.unwrap();
        sqlx::query("INSERT INTO sources(tenant_id,source_id,filename,content_hash,media_type,blob_uri,storage_backend,bytes_len)
          VALUES('demo',$1,'partial',$2,'text/plain','pg:test','pg',5)")
            .bind(&sid).bind(&hash).execute(pool).await.unwrap();
        sqlx::query(
            "INSERT INTO source_retention(tenant_id,source_id,path,denied,cleanup_state)
            VALUES('demo',$1,'partial',true,'pending')",
        )
        .bind(&sid)
        .execute(pool)
        .await
        .unwrap();
        sqlx::query("INSERT INTO original_moves(move_id,source_identity,target_identity) VALUES($1,'pg',$2)")
            .bind(id).bind(&active).execute(pool).await.unwrap();
        sqlx::query("INSERT INTO original_switches(move_id,source_backend,target_backend,phase,recovery_seconds,closed_at)
            VALUES($1,'pg','file','active',3600,now())").bind(id).execute(pool).await.unwrap();
        sqlx::query("UPDATE original_write_gate SET active_store=$1")
            .bind(&active)
            .execute(pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO original_move_locations(move_id,tenant_id,kind,object_id,location,path,bytes_len,sha256,media_type)
            SELECT $1,'demo','source',$2,l,'partial',5,$3,'text/plain' FROM unnest(ARRAY['source','target']) l")
            .bind(id).bind(&sid).bind(format!("{:x}",Sha256::digest(b"older"))).execute(pool).await.unwrap();
        let mut previous = Retirement {
            id,
            location: "source".into(),
            inactive: "pg".into(),
            actor: "test".into(),
            whole: true,
            expected_active: active,
            minimum_seconds: 0.0,
        };
        let e = previous.find(pool, "demo", "source", &sid).await.unwrap();
        assert!(previous.validate(pool).await.is_err());
        previous.whole = false;
        assert!(previous
            .close(pool, &e, Proof::Postgres, None)
            .await
            .is_err());
        assert!(source.exists(&key).await.unwrap());
        assert!(previous
            .close(pool, &e, Proof::Postgres, Some(Proof::Declared))
            .await
            .is_err());
        previous
            .close(pool, &e, Proof::Postgres, Some(Proof::Absent))
            .await
            .unwrap();
        assert!(!source.exists(&key).await.unwrap());
        assert!(
            munarium_store_pg::source_retention::cleanup_one(pool, "demo", &sid)
                .await
                .unwrap()
        );
        sign_off(&a).await;
    }

    #[tokio::test]
    #[cfg_attr(not(munarium_test_database), ignore = "PostgreSQL required")]
    async fn retirement_observes_the_window_and_rechecks_authorized_deletion() {
        use munarium_store_pg::original_retirement::{Proof, Retirement};
        let (_db, mut cfg) = crate::datastore_jobs::drain_tests::isolated_postgres()
            .await
            .unwrap();
        let root = tempfile::tempdir().unwrap();
        cfg.source_store = Config::File {
            root: root.path().to_str().unwrap().to_owned(),
        };
        let active = identity(&cfg.source_store);
        let a = AppState::new(cfg).await.unwrap();
        join(&a).await.unwrap();
        beat(&a).await.unwrap();
        let pool = a.pg_pool().unwrap();
        let id = Uuid::new_v4();
        let hash = format!("{:x}", Sha256::digest(b"hello"));
        let key = SourceKey::new("demo", "shared", &hash).unwrap();
        let sid = key.source_id();
        let old = PgSourceStore::new(pool.clone());
        let artifact = SourceKey::new("demo", "evidence/keep", &hash).unwrap();
        for k in [&key, &artifact] {
            old.put(k, "text/plain", b"hello").await.unwrap();
            a.source_store()
                .put(k, "text/plain", b"hello")
                .await
                .unwrap();
        }
        sqlx::query("INSERT INTO sources(tenant_id,source_id,filename,content_hash,media_type,blob_uri,storage_backend,bytes_len)
          VALUES('demo',$1,'shared',$2,'text/plain','file:test','file',5)")
            .bind(&sid).bind(&hash).execute(pool).await.unwrap();
        sqlx::query("INSERT INTO collection_sources(tenant_id,collection_id,source_id) VALUES('demo','one',$1),('demo','two',$1)")
            .bind(&sid).execute(pool).await.unwrap();
        let mut m = crate::evidence_routes::tests::manifest(0, &[]);
        m["tenant"] = "demo".into();
        m["bytes_len"] = 5.into();
        m["artifact_hash"] = format!("sha256:{hash}").into();
        sqlx::query("INSERT INTO evidence_artifacts(tenant_id,evidence_id,state,manifest,domain_key,logical_result_hash,
            artifact_hash,bytes_len,media_type,kind,access_level,blob_path,expires_at)
            VALUES('demo','keep','committed',$1,'keep','b',$2,5,'text/plain','table',0,'evidence/keep',now()+interval '1 day')")
            .bind(m).bind(format!("sha256:{hash}")).execute(pool).await.unwrap();
        sqlx::query("INSERT INTO original_moves(move_id,source_identity,target_identity) VALUES($1,'pg',$2)")
            .bind(id).bind(&active).execute(pool).await.unwrap();
        sqlx::query("INSERT INTO original_switches(move_id,source_backend,target_backend,phase,recovery_seconds,closed_at)
            VALUES($1,'pg','file','active',3600,now()-interval '5 days')").bind(id).execute(pool).await.unwrap();
        sqlx::query("UPDATE original_write_gate SET active_store=$1")
            .bind(&active)
            .execute(pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO original_move_locations(move_id,tenant_id,kind,object_id,location,path,bytes_len,sha256,media_type,verified_pass)
            SELECT $1,'demo',kind,obj,l,path,5,$3,'text/plain',$1 FROM unnest(ARRAY['source','target']) l
              CROSS JOIN (VALUES ('source',$2,'shared'),('evidence','keep','evidence/keep')) AS items(kind,obj,path)")
            .bind(id).bind(&sid).bind(&hash).execute(pool).await.unwrap();
        let mut previous = Retirement {
            id,
            location: "source".into(),
            inactive: "pg".into(),
            actor: "test".into(),
            whole: true,
            expected_active: active,
            minimum_seconds: 86400.0,
        };
        let shared = previous.find(pool, "demo", "source", &sid).await.unwrap();
        let e = previous
            .find(pool, "demo", "evidence", "keep")
            .await
            .unwrap();
        assert!(previous.validate(pool).await.is_err());
        previous.whole = false;
        sqlx::query(
            "UPDATE original_move_locations SET purge_requested_at=now() WHERE kind='evidence'",
        )
        .execute(pool)
        .await
        .unwrap();
        assert!(previous
            .close(pool, &e, Proof::Postgres, None)
            .await
            .is_err());
        assert!(old.exists(&artifact).await.unwrap());
        assert!(
            matches!(crate::evidence_api::op_purge(&a,"demo","keep").await,Err(crate::error::ApiError::Custom(e)) if e.slug=="evidence-delete-retry")
        );
        let hold = |h: bool| {
            sqlx::query("UPDATE evidence_artifacts SET legal_hold=$1 WHERE tenant_id='demo' AND evidence_id='keep'").bind(h).execute(pool)
        };
        hold(true).await.unwrap();
        assert!(previous
            .close(pool, &e, Proof::Postgres, None)
            .await
            .is_err());
        assert!(old.exists(&artifact).await.unwrap());
        hold(false).await.unwrap();
        previous
            .close(pool, &e, Proof::Postgres, None)
            .await
            .unwrap();
        assert!(!old.exists(&artifact).await.unwrap());
        assert!(a.source_store().exists(&artifact).await.unwrap());
        assert_eq!(db::retry_count(pool).await.unwrap(), 1);
        assert!(crate::evidence_api::op_purge(&a, "demo", "keep")
            .await
            .unwrap());
        assert_eq!(db::retry_count(pool).await.unwrap(), 0);
        previous.whole = true;
        sqlx::query("UPDATE original_switches SET release_observed_at=now()-interval '2 hours' WHERE move_id=$1").bind(id).execute(pool).await.unwrap();
        assert!(previous
            .close(pool, &shared, Proof::Postgres, None)
            .await
            .is_err());
        sqlx::query("UPDATE original_switches SET release_observed_at=now()-interval '2 days' WHERE move_id=$1").bind(id).execute(pool).await.unwrap();
        previous
            .close(pool, &shared, Proof::Postgres, None)
            .await
            .unwrap();
        assert!(!old.exists(&key).await.unwrap());
        assert_eq!(
            a.source_store().get_bounded(&key, 5).await.unwrap(),
            b"hello"
        );
        sign_off(&a).await;
    }
}

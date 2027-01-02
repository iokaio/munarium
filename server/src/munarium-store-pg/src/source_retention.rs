// SPDX-License-Identifier: Apache-2.0
//! Durable source denial and transactional cleanup of PostgreSQL originals.
use crate::storage_err;
use async_trait::async_trait;
use munarium_core::{
    sources::{
        buffered, Bytes, SourceDigest, SourceKey, SourceReadResult, SourceReceiver, SourceStore,
        SourceWrite, SourceWriteResult, VerifiedWrite,
    },
    KernelError, Result,
};
use sqlx::{PgPool, Postgres, Row, Transaction};
use std::sync::Arc;

pub const DENIED_PREFIX: &str = "source-denied: ";
pub fn denied() -> KernelError {
    KernelError::InvalidInput(format!(
        "{DENIED_PREFIX}source content is unavailable under the tenant retention policy"
    ))
}

/// The write trigger can still refuse a write after a caller's check.
pub fn storage_or_denied(error: sqlx::Error) -> KernelError {
    if crate::search_deadline::ran_out(&error) {
        crate::search_deadline::refused()
    } else if error.as_database_error().is_some_and(|e| {
        e.code().as_deref() == Some("23514")
            && e.message() == "source is denied by retention policy"
    }) {
        denied()
    } else {
        KernelError::Storage(error.to_string())
    }
}

/// Serialize source-derived cache access with denial and original cleanup.
pub async fn lock_source(
    tx: &mut Transaction<'_, Postgres>,
    tenant: &str,
    path: &str,
) -> Result<()> {
    sqlx::query(
        "SELECT pg_advisory_xact_lock(hashtextextended('source-retention/' || $1 || '/' || $2, 0))",
    )
    .bind(tenant)
    .bind(path)
    .execute(&mut **tx)
    .await
    .map_err(storage_err)?;
    Ok(())
}

// Writers of a tenant share one lock and a denial takes it alone, whatever the
// number of documents. The database takes it for each written row and each new
// denial (migration 0181). These statements name the same lock.

/// An index build calls this when it starts. It promises [`hold_denials`] and a
/// check of its sources before it commits, so that its extraction states lock
/// nothing until then.
pub async fn build_checks_retention(tx: &mut Transaction<'_, Postgres>) -> Result<()> {
    sqlx::query("SELECT set_config('munarium.build_checks_retention', 'on', true)")
        .execute(&mut **tx)
        .await
        .map_err(storage_err)?;
    Ok(())
}

/// Waits for the denials of the tenant that are in progress and holds back new
/// ones until this transaction ends. A later check sees every denial.
pub async fn hold_denials(tx: &mut Transaction<'_, Postgres>, tenant: &str) -> Result<()> {
    sqlx::query(
        "SELECT pg_advisory_xact_lock_shared(hashtext('munarium:source-retention'), hashtext($1))",
    )
    .bind(tenant)
    .execute(&mut **tx)
    .await
    .map_err(storage_err)?;
    Ok(())
}

/// Waits for every writer of the tenant and holds back new ones until this
/// transaction ends.
async fn exclude_writers(tx: &mut Transaction<'_, Postgres>, tenant: &str) -> Result<()> {
    sqlx::query(
        "SELECT pg_advisory_xact_lock(hashtext('munarium:source-retention'), hashtext($1))",
    )
    .bind(tenant)
    .execute(&mut **tx)
    .await
    .map_err(storage_err)?;
    Ok(())
}

pub async fn assert_sources(pool: &PgPool, tenant: &str, ids: &[String]) -> Result<()> {
    if ids.is_empty() {
        return Ok(());
    }
    let found: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM source_retention WHERE tenant_id=$1 AND source_id=ANY($2) AND denied)")
        .bind(tenant).bind(ids).fetch_one(&mut *crate::search_deadline::reader(pool).await.map_err(storage_err)?).await.map_err(storage_err)?;
    if found {
        Err(denied())
    } else {
        Ok(())
    }
}

/// The last step of an index build that started with [`build_checks_retention`]:
/// refuse it if one of the sources that it read is denied by now.
pub async fn assert_built_sources(
    tx: &mut Transaction<'_, Postgres>,
    tenant: &str,
    ids: &[String],
) -> Result<()> {
    hold_denials(tx, tenant).await?;
    let found: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM source_retention WHERE tenant_id=$1 AND source_id=ANY($2) AND denied)")
        .bind(tenant).bind(ids).fetch_one(&mut **tx).await.map_err(storage_err)?;
    if found {
        Err(denied())
    } else {
        Ok(())
    }
}

/// Those of `ids` that are denied.
pub async fn denied_among(pool: &PgPool, tenant: &str, ids: &[String]) -> Result<Vec<String>> {
    sqlx::query_scalar(
        "SELECT source_id FROM source_retention
          WHERE tenant_id=$1 AND source_id=ANY($2) AND denied",
    )
    .bind(tenant)
    .bind(ids)
    .fetch_all(pool)
    .await
    .map_err(storage_err)
}

pub async fn assert_session(pool: &PgPool, tenant: &str, session: &str) -> Result<()> {
    let found: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM session_turns t JOIN source_retention r ON r.tenant_id=t.tenant_id WHERE t.tenant_id=$1 AND t.session_id=$2 AND r.denied AND EXISTS(SELECT 1 FROM jsonb_array_elements(CASE WHEN jsonb_typeof(t.hits)='array' THEN t.hits ELSE '[]'::jsonb END) h WHERE h->>'source_id'=r.source_id))")
        .bind(tenant).bind(session).fetch_one(pool).await.map_err(storage_err)?;
    if found {
        Err(denied())
    } else {
        Ok(())
    }
}

/// A bound scope is conservatively unavailable, including old pins and derived
/// vocabularies. Immutable artifacts and retained audit history are not erased.
pub async fn assert_scope<'e>(
    db: impl sqlx::PgExecutor<'e>,
    tenant: &str,
    kind: &str,
    id: &str,
) -> Result<()> {
    let found: bool = if kind == "collection" {
        sqlx::query_scalar(
            "SELECT collection_retention_denied($1, $2, (
            SELECT manifest->'retention_exclusions' FROM index_versions
             WHERE tenant_id=$1 AND collection_id=$2 AND active
        ))",
        )
        .bind(tenant)
        .bind(id)
        .fetch_one(db)
        .await
        .map_err(storage_err)?
    } else {
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM source_retention r JOIN sources s ON s.tenant_id=r.tenant_id AND s.source_id=r.source_id WHERE r.tenant_id=$1 AND r.denied AND s.shape_ref=$2)")
            .bind(tenant).bind(id).fetch_one(db).await.map_err(storage_err)?
    };
    if found {
        Err(denied())
    } else {
        Ok(())
    }
}

/// Check the selected version before reading any derived data or changing
/// the active pointer. Callers keep their own missing-version handling.
pub async fn assert_collection_version<'e>(
    db: impl sqlx::PgExecutor<'e>,
    tenant: &str,
    collection: &str,
    version: &str,
) -> Result<()> {
    let denied: Option<bool> = sqlx::query_scalar(
        "SELECT collection_retention_denied($1, $2, manifest->'retention_exclusions')
           FROM index_versions WHERE tenant_id=$1 AND collection_id=$2 AND id=$3",
    )
    .bind(tenant)
    .bind(collection)
    .bind(version)
    .fetch_optional(db)
    .await
    .map_err(storage_err)?;
    if denied == Some(true) {
        return Err(self::denied());
    }
    Ok(())
}

pub struct GuardedSources {
    pool: PgPool,
    inner: Arc<dyn SourceStore>,
}
impl GuardedSources {
    pub fn new(pool: PgPool, inner: Arc<dyn SourceStore>) -> Self {
        Self { pool, inner }
    }
    async fn check(&self, key: &SourceKey) -> Result<()> {
        // A stopped heartbeat does not prove that no reader remains.
        // Check the restore fence together with the ordinary denial check.
        let source = (!key
            .path
            .starts_with(munarium_core::evidence::EVIDENCE_PATH_PREFIX))
        .then(|| key.source_id());
        let (offline, blocked): (bool, bool) = sqlx::query_as(
            "SELECT restore_owner IS NOT NULL, EXISTS(SELECT FROM source_retention
             WHERE tenant_id=$1 AND source_id=$2 AND denied)
             FROM original_write_gate WHERE singleton",
        )
        .bind(&key.tenant)
        .bind(source)
        .fetch_one(&self.pool)
        .await
        .map_err(storage_err)?;
        if offline {
            return Err(KernelError::Storage(
                "original store restore in progress".into(),
            ));
        }
        if blocked {
            return Err(denied());
        }
        Ok(())
    }
    async fn publish(
        &self,
        key: &SourceKey,
        write: impl std::future::Future<Output = Result<String>> + Send,
    ) -> Result<String> {
        crate::original_writers::run(Some(&self.pool), async {
            self.check(key).await?;
            crate::original_writers::before_io(Some(&self.pool), key, self.inner.store_identity())
                .await?;
            let result = write.await?;
            self.check(key).await?;
            Ok(result)
        })
        .await
    }
}

/// The pieces go to the inner store. Publication is checked like a PUT.
struct GuardedWrite<'a, W: ?Sized> {
    store: &'a GuardedSources,
    key: &'a SourceKey,
    inner: Box<W>,
}

#[async_trait]
impl<'a> SourceWrite<'a> for GuardedWrite<'a, dyn SourceWrite<'a> + 'a> {
    async fn write_chunk(&mut self, bytes: Bytes) -> SourceWriteResult<()> {
        self.inner.write_chunk(bytes).await
    }
    fn verify(self: Box<Self>) -> SourceWriteResult<Box<dyn VerifiedWrite + 'a>> {
        Ok(Box::new(GuardedWrite {
            store: self.store,
            key: self.key,
            inner: self.inner.verify()?,
        }))
    }
    async fn abort(self: Box<Self>) {
        self.inner.abort().await;
    }
}

#[async_trait]
impl<'a> VerifiedWrite for GuardedWrite<'a, dyn VerifiedWrite + 'a> {
    async fn finish(self: Box<Self>) -> Result<String> {
        let (store, key) = (self.store, self.key);
        let inner = self.inner;
        store.publish(key, inner.finish()).await
    }
    async fn abort(self: Box<Self>) {
        self.inner.abort().await;
    }
}

#[async_trait]
impl SourceStore for GuardedSources {
    async fn put(&self, key: &SourceKey, media_type: &str, bytes: &[u8]) -> Result<String> {
        self.publish(key, self.inner.put(key, media_type, bytes))
            .await
    }
    async fn begin_write<'a>(
        &'a self,
        key: &'a SourceKey,
        media_type: &'a str,
        expected: usize,
        limit: usize,
    ) -> SourceWriteResult<Box<dyn SourceWrite<'a> + 'a>> {
        if self.write_piece(expected) == expected {
            return buffered(self, key, media_type, expected, limit);
        }
        // These pieces reach the store before `finish`. The caller must
        // already be a registered writer, for the whole time of the write.
        self.check(key).await?;
        crate::original_writers::before_io(Some(&self.pool), key, self.inner.store_identity())
            .await?;
        let inner = self
            .inner
            .begin_write(key, media_type, expected, limit)
            .await?;
        Ok(Box::new(GuardedWrite {
            store: self,
            key,
            inner,
        }))
    }
    fn write_piece(&self, len: usize) -> usize {
        self.inner.write_piece(len)
    }
    fn largest(&self) -> u64 {
        self.inner.largest()
    }
    async fn get(&self, key: &SourceKey) -> Result<Vec<u8>> {
        self.check(key).await?;
        let bytes = self.inner.get(key).await?;
        self.check(key).await?;
        Ok(bytes)
    }
    async fn get_bounded(&self, key: &SourceKey, max_bytes: usize) -> Result<Vec<u8>> {
        self.check(key).await?;
        let bytes = self.inner.get_bounded(key, max_bytes).await?;
        self.check(key).await?;
        Ok(bytes)
    }
    async fn digest(&self, key: &SourceKey) -> Result<SourceDigest> {
        self.check(key).await?;
        let digest = self.inner.digest(key).await?;
        self.check(key).await?;
        Ok(digest)
    }
    async fn read_to(
        &self,
        key: &SourceKey,
        len: u64,
        sink: &mut dyn SourceReceiver,
    ) -> SourceReadResult {
        self.check(key).await?;
        // The inner read has released its connection before the second check.
        self.inner.read_to(key, len, sink).await?;
        self.check(key).await?;
        Ok(())
    }

    async fn read_window(&self, key: &SourceKey, offset: u64) -> Result<(u64, Vec<u8>)> {
        self.check(key).await?;
        let result = self.inner.read_window(key, offset).await?;
        self.check(key).await?;
        Ok(result)
    }

    async fn exists(&self, key: &SourceKey) -> Result<bool> {
        self.check(key).await?;
        self.inner.exists(key).await
    }
    async fn delete(&self, key: &SourceKey) -> Result<()> {
        crate::original_writers::run(Some(&self.pool), async {
            self.check(key).await?;
            crate::original_writers::before_io(Some(&self.pool), key, self.inner.store_identity())
                .await?;
            self.inner.delete(key).await
        })
        .await
    }
    fn store_identity(&self) -> &str {
        self.inner.store_identity()
    }
    fn backend_id(&self) -> &'static str {
        self.inner.backend_id()
    }
}

/// Management transition. `deny` is permanent for this stable path. Holds do
/// not grant read access, and releasing a hold never releases a denial.
pub async fn change(pool: &PgPool, tenant: &str, path: &str, action: &str) -> Result<()> {
    let mut tx = pool.begin().await.map_err(storage_err)?;
    change_in(&mut tx, tenant, path, action).await?;
    tx.commit().await.map_err(storage_err)
}

// Denial freezes the source address even if a switch completes or is
// reversed. Match the physical PostgreSQL copy of this path, including
// a location handed back to ordinary cleanup. Callers hold the path lock.
pub(crate) async fn returned_to_pg(
    tx: &mut Transaction<'_, Postgres>,
    tenant: &str,
    id: &str,
    path: &str,
) -> Result<bool> {
    sqlx::query_scalar(
        "SELECT EXISTS(
        SELECT FROM original_move_locations l
        JOIN original_moves m USING(move_id)
        JOIN original_switches sw USING(move_id)
        JOIN source_retention r ON r.tenant_id=$1 AND r.source_id=$2 AND r.path=$3 AND r.denied
        WHERE l.tenant_id=$1 AND l.kind='source' AND l.object_id=$2 AND l.path=$3
          AND l.retired_at IS NULL AND sw.closed_at IS NOT NULL
          AND CASE WHEN l.location='source' THEN m.source_identity
                   WHEN sw.target_backend='pg' THEN 'pg'
                   ELSE coalesce(m.restored_store,m.target_identity) END='pg'
          AND EXISTS(SELECT FROM original_write_gate WHERE singleton AND active_store='pg'))",
    )
    .bind(tenant)
    .bind(id)
    .bind(path)
    .fetch_one(&mut **tx)
    .await
    .map_err(storage_err)
}

async fn pg_original(
    tx: &mut Transaction<'_, Postgres>,
    tenant: &str,
    id: &str,
    path: &str,
) -> Result<bool> {
    let backend: Option<String> = sqlx::query_scalar(
        "SELECT storage_backend FROM sources
      WHERE tenant_id=$1 AND source_id=$2 AND filename=$3",
    )
    .bind(tenant)
    .bind(id)
    .bind(path)
    .fetch_optional(&mut **tx)
    .await
    .map_err(storage_err)?;
    match backend.as_deref() {
        None => Ok(false),
        Some("pg") => Ok(true),
        Some(_) => returned_to_pg(tx, tenant, id, path).await,
    }
}

/// Apply a reviewed action in the transaction that consumes its decision.
pub async fn change_in(
    tx: &mut Transaction<'_, Postgres>,
    tenant: &str,
    path: &str,
    action: &str,
) -> Result<()> {
    munarium_core::sources::refuse_reserved_document_path(path)?;
    let key = SourceKey::new(tenant, path, "")?;
    if !["deny", "deny-and-erase-pg-original", "hold", "release-hold"].contains(&action) {
        return Err(KernelError::InvalidInput(
            "unknown source retention action".into(),
        ));
    }
    // The path first, then the tenant: a writer takes them in this order.
    lock_source(tx, tenant, path).await?;
    if action.starts_with("deny") {
        exclude_writers(tx, tenant).await?;
    }
    if action == "deny-and-erase-pg-original"
        && !pg_original(tx, tenant, &key.source_id(), path).await?
    {
        return Err(KernelError::InvalidInput("original cleanup requires an existing PostgreSQL source or a recorded copy on the active PostgreSQL store".into()));
    }
    sqlx::query("INSERT INTO source_retention (tenant_id,source_id,path) VALUES ($1,$2,$3) ON CONFLICT DO NOTHING")
        .bind(tenant).bind(key.source_id()).bind(path).execute(&mut **tx).await.map_err(storage_err)?;
    let row = sqlx::query(
        "SELECT cleanup_state FROM source_retention WHERE tenant_id=$1 AND source_id=$2 FOR UPDATE",
    )
    .bind(tenant)
    .bind(key.source_id())
    .fetch_one(&mut **tx)
    .await
    .map_err(storage_err)?;
    if action == "hold" && row.get::<String, _>("cleanup_state") == "completed" {
        return Err(KernelError::InvalidInput(
            "the original was already erased; a hold cannot restore it".into(),
        ));
    }
    sqlx::query("UPDATE source_retention SET denied=denied OR $3, hold=CASE WHEN $4='hold' THEN true WHEN $4='release-hold' THEN false ELSE hold END, cleanup_state=CASE WHEN $4='deny-and-erase-pg-original' AND cleanup_state<>'completed' THEN 'pending' ELSE cleanup_state END, updated_at=now() WHERE tenant_id=$1 AND source_id=$2")
        .bind(tenant).bind(key.source_id()).bind(action.starts_with("deny")).bind(action).execute(&mut **tx).await.map_err(storage_err)?;
    Ok(())
}

/// The retention state of one source.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Retention {
    pub source_id: String,
    pub path: String,
    pub denied: bool,
    pub hold: bool,
    pub cleanup_state: String,
    pub cleanup_blocked: Option<String>,
    pub updated_at: chrono::DateTime<chrono::Utc>,
}

// Report outstanding external addresses at read time, including the
// initial response before any cleanup worker has visited this request.
const RETENTION: &str = "SELECT source_id, path, denied, hold, cleanup_state,
     CASE WHEN r.denied AND x.external IS NOT NULL
       THEN coalesce(r.cleanup_blocked,'move-cleanup-pending') || ' external=' || x.external
       ELSE r.cleanup_blocked END AS cleanup_blocked, updated_at
     FROM source_retention r CROSS JOIN LATERAL (
       SELECT string_agg(DISTINCT physical,',' ORDER BY physical) FILTER(WHERE physical<>'pg') AS external
       FROM (SELECT CASE WHEN l.location='source' THEN m.source_identity
               WHEN sw.target_backend='pg' THEN 'pg' ELSE coalesce(m.restored_store,m.target_identity) END physical
           FROM original_move_locations l JOIN original_moves m USING(move_id)
           LEFT JOIN original_switches sw USING(move_id)
           WHERE l.tenant_id=$1 AND l.kind='source' AND l.object_id=r.source_id
             AND l.retired_at IS NULL AND l.ordinary_cleanup_at IS NULL) copies
     ) x WHERE r.tenant_id = $1";

/// The state of a path that [`change`] has touched.
pub async fn state_of(pool: &PgPool, tenant: &str, path: &str) -> Result<Retention> {
    sqlx::query_as(&format!("{RETENTION} AND path = $2"))
        .bind(tenant)
        .bind(path)
        .fetch_one(pool)
        .await
        .map_err(storage_err)
}

/// Up to `limit` states after the source ID `after`, in the order of the IDs.
pub async fn list(pool: &PgPool, tenant: &str, after: &str, limit: i64) -> Result<Vec<Retention>> {
    sqlx::query_as(&format!(
        "{RETENTION} AND source_id > $2 ORDER BY source_id LIMIT $3"
    ))
    .bind(tenant)
    .bind(after)
    .bind(limit)
    .fetch_all(pool)
    .await
    .map_err(storage_err)
}

/// A failed transaction leaves both bytes and pending work intact. Shared
/// collection ownership or a hold keeps the job pending with an explicit reason.
pub async fn cleanup_one(pool: &PgPool, tenant: &str, id: &str) -> Result<bool> {
    let path: Option<String> = sqlx::query_scalar("SELECT path FROM source_retention WHERE tenant_id=$1 AND source_id=$2 AND cleanup_state='pending'")
        .bind(tenant).bind(id).fetch_optional(pool).await.map_err(storage_err)?;
    let Some(path) = path else {
        return Ok(false);
    };
    let mut tx = pool.begin().await.map_err(storage_err)?;
    lock_source(&mut tx, tenant, &path).await?;
    let hold: Option<bool> = sqlx::query_scalar("SELECT hold FROM source_retention WHERE tenant_id=$1 AND source_id=$2 AND path=$3 AND denied AND cleanup_state='pending' FOR UPDATE")
        .bind(tenant).bind(id).bind(&path).fetch_optional(&mut *tx).await.map_err(storage_err)?;
    let Some(hold) = hold else {
        return Ok(false);
    };
    // The store may have changed while an outstanding copy blocked
    // erasure. Rotate that request like other blockers. If retirement
    // already removed the row, ordinary cleanup can finish without a DELETE.
    let may_delete = pg_original(&mut tx, tenant, id, &path).await?;
    let name = format!("{tenant}/{path}");
    let waiting = !may_delete
        && sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT FROM source_blobs WHERE tenant_id=$1 AND blob_name=$2)",
        )
        .bind(tenant)
        .bind(&name)
        .fetch_one(&mut *tx)
        .await
        .map_err(storage_err)?;
    let owners: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM collection_sources WHERE tenant_id=$1 AND source_id=$2",
    )
    .bind(tenant)
    .bind(id)
    .fetch_one(&mut *tx)
    .await
    .map_err(storage_err)?;
    let pending = sqlx::query(
        "UPDATE original_move_locations SET purge_requested_at=coalesce(purge_requested_at,now())
         WHERE tenant_id=$1 AND kind='source' AND object_id=$2 AND retired_at IS NULL AND ordinary_cleanup_at IS NULL",
    )
    .bind(tenant)
    .bind(id)
    .execute(&mut *tx)
    .await
    .map_err(storage_err)?
    .rows_affected()
        > 0;
    // The denied text can leave the cache before the last copy of
    // the original is retired. Keep the existing hold and owner checks.
    if !hold && owners <= 1 {
        sqlx::query(
            "DELETE FROM extraction_cache c USING extraction_cache_sources s
         WHERE s.tenant_id=$1 AND s.source_id=$2
           AND (c.tenant_id,c.collection_id,c.content_sha256,c.descriptor_sha256) =
               (s.tenant_id,s.collection_id,s.content_sha256,s.descriptor_sha256)",
        )
        .bind(tenant)
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(storage_err)?;
    }
    if hold || owners > 1 || pending || waiting || !crate::original_writers::open(&mut tx).await? {
        sqlx::query("UPDATE source_retention SET cleanup_blocked=$3, updated_at=now() WHERE tenant_id=$1 AND source_id=$2")
            .bind(tenant).bind(id).bind(if hold {"hold"} else if owners>1 {"shared-source"} else {"move-cleanup-pending"}).execute(&mut *tx).await.map_err(storage_err)?;
        tx.commit().await.map_err(storage_err)?;
        return Ok(false);
    }
    if may_delete {
        sqlx::query("DELETE FROM source_blobs WHERE tenant_id=$1 AND blob_name=$2")
            .bind(tenant)
            .bind(&name)
            .execute(&mut *tx)
            .await
            .map_err(storage_err)?;
    }
    crate::quota::forget(&mut tx, tenant, "source", id).await?;
    sqlx::query("UPDATE source_retention SET cleanup_state='completed',cleanup_blocked=NULL,updated_at=now() WHERE tenant_id=$1 AND source_id=$2")
        .bind(tenant).bind(id).execute(&mut *tx).await.map_err(storage_err)?;
    tx.commit().await.map_err(storage_err)?;
    Ok(true)
}

pub async fn sweep(pool: &PgPool) -> Result<()> {
    // A cancelled upload cannot release its permit. A publishing transaction
    // pins its row, so leave that one for the next sweep.
    loop {
        let deleted = sqlx::query(
            "DELETE FROM original_writers WHERE writer_id IN (
        SELECT writer_id FROM original_writers WHERE expires_at <= statement_timestamp()
        ORDER BY expires_at LIMIT 512 FOR UPDATE SKIP LOCKED)",
        )
        .execute(pool)
        .await
        .map_err(storage_err)?;
        if deleted.rows_affected() < 512 {
            break;
        }
    }
    let jobs: Vec<(String,String)> = sqlx::query_as("SELECT tenant_id,source_id FROM source_retention WHERE cleanup_state='pending' ORDER BY updated_at LIMIT 32")
        .fetch_all(pool).await.map_err(storage_err)?;
    let mut first_error = None;
    for (tenant, id) in jobs {
        if let Err(error) = cleanup_one(pool, &tenant, &id).await {
            sqlx::query("UPDATE source_retention SET cleanup_blocked='storage-error',updated_at=now() WHERE tenant_id=$1 AND source_id=$2 AND cleanup_state='pending'")
                .bind(&tenant).bind(&id).execute(pool).await.map_err(storage_err)?;
            first_error.get_or_insert(error);
        }
    }
    first_error.map_or(Ok(()), Err)
}

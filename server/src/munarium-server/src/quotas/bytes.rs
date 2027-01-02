// SPDX-License-Identifier: Apache-2.0
//! A ticket reserves capacity without holding a pool connection while the
//! caller sends data. Storage consumes it in each metadata transaction.
use super::{
    invalid, lock,
    minute::{identity, Refusal},
    storage, Quotas, DAY, STORED,
};
use crate::state::AppState;
use axum::http::HeaderMap;
use munarium_core::{sources::SourceKey, KernelError, Result};
use munarium_store_pg::quota;
use sqlx::PgConnection;
use std::sync::Arc;
use uuid::Uuid;

fn unavailable() -> KernelError {
    KernelError::Storage("upload accounting unavailable".into())
}

pub(crate) fn route(method: &str, path: &str) -> bool {
    matches!(
        (method, path),
        ("PUT", "/v1/sources" | "/v1/evidence/{evidence_id}/bytes")
            | (
                "POST",
                "/v1/ingest"
                    | "/v1/ingest/batch"
                    | "/v1/ingest/bulk/{bulk_id}/chunk"
                    | "/v1/evidence"
            )
    )
}

#[derive(Clone)]
struct Ticket {
    quotas: Arc<Quotas>,
    tenant: String,
    id: Uuid,
}

impl Ticket {
    async fn release(&self) -> Result<()> {
        let pool = self.quotas.database()?;
        let pending:Option<(String,String,String,i64)>=sqlx::query_as(
            "SELECT e.evidence_id,e.blob_path,e.artifact_hash,e.bytes_len FROM quota_holds h JOIN evidence_artifacts e USING(tenant_id,evidence_id)
            WHERE h.tenant_id=$1 AND h.ticket=$2 AND e.purged_at IS NULL")
            .bind(&self.tenant).bind(self.id).fetch_optional(pool).await.map_err(storage)?;
        if let Some((id, path, hash, n)) = pending {
            let key = SourceKey::new(&self.tenant, &path, hash.trim_start_matches("sha256:"))?;
            if self.quotas.sources.exists(&key).await? {
                return self
                    .quotas
                    .finish_grant(&self.tenant, &id, &hash, n, self.id)
                    .await;
            }
        }
        sqlx::query("DELETE FROM quota_holds WHERE tenant_id=$1 AND ticket=$2")
            .bind(&self.tenant)
            .bind(self.id)
            .execute(pool)
            .await
            .map_err(storage)?;
        Ok(())
    }
}

impl Quotas {
    /// Serialize a tenant's first policy with admissions. Reading metadata avoids
    /// downloading any objects. A legacy spent grant needs an existence check.
    pub(super) async fn baseline(&self, db: &mut PgConnection, tenant: &str) -> Result<()> {
        let active:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM quota_policies WHERE tenant_id=$1 AND quota IN ($2,$3) AND ceiling IS NOT NULL)")
            .bind(tenant).bind(DAY).bind(STORED).fetch_one(&mut *db).await.map_err(storage)?;
        if active {
            return Ok(());
        }
        let busy:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM quota_holds WHERE tenant_id=$1 AND (expires_at>clock_timestamp() OR evidence_id IS NOT NULL))")
            .bind(tenant).fetch_one(&mut *db).await.map_err(storage)?;
        if busy {
            return Err(KernelError::InvalidInput(
                "wait for active uploads before enabling a byte quota".into(),
            ));
        }
        sqlx::query("SET LOCAL statement_timeout='5s'")
            .execute(&mut *db)
            .await
            .map_err(storage)?;
        sqlx::query("DELETE FROM quota_content c WHERE c.tenant_id=$1 AND (
            (kind='source' AND NOT EXISTS(SELECT 1 FROM sources s LEFT JOIN source_retention r USING(tenant_id,source_id)
             WHERE s.tenant_id=c.tenant_id AND s.source_id=c.content_id AND s.content_hash=c.digest AND r.cleanup_state IS DISTINCT FROM 'completed'))
            OR (kind='evidence' AND NOT EXISTS(SELECT 1 FROM evidence_artifacts e WHERE e.tenant_id=c.tenant_id AND e.evidence_id=c.content_id AND e.purged_at IS NULL)))")
            .bind(tenant).execute(&mut *db).await.map_err(storage)?;
        sqlx::query("INSERT INTO quota_content(tenant_id,kind,content_id,digest,application_id,bytes_len)
            SELECT s.tenant_id,'source',s.source_id,s.content_hash,'',s.bytes_len FROM sources s LEFT JOIN source_retention r USING(tenant_id,source_id)
            WHERE s.tenant_id=$1 AND r.cleanup_state IS DISTINCT FROM 'completed'
            UNION ALL SELECT tenant_id,'evidence',evidence_id,artifact_hash,'',bytes_len FROM evidence_artifacts
            WHERE tenant_id=$1 AND state='committed' AND purged_at IS NULL ON CONFLICT DO NOTHING")
            .bind(tenant).execute(&mut *db).await.map_err(storage)?;
        let pending:Vec<(String,String,String,i64)>=sqlx::query_as("SELECT e.evidence_id,e.blob_path,e.artifact_hash,e.bytes_len FROM evidence_artifacts e
            WHERE tenant_id=$1 AND state='pending' AND EXISTS(SELECT 1 FROM evidence_grants g WHERE g.tenant_id=e.tenant_id AND g.evidence_id=e.evidence_id AND used_at IS NOT NULL)
            AND NOT EXISTS(SELECT 1 FROM quota_content c WHERE c.tenant_id=e.tenant_id AND kind='evidence' AND content_id=e.evidence_id) LIMIT 1001")
            .bind(tenant).fetch_all(&mut *db).await.map_err(storage)?;
        if pending.len() > 1000 {
            return Err(KernelError::InvalidInput(
                "finish pending evidence uploads before enabling a byte quota".into(),
            ));
        }
        for (id, path, hash, n) in pending {
            let key = SourceKey::new(tenant, &path, hash.trim_start_matches("sha256:"))?;
            if self.sources.exists(&key).await? {
                sqlx::query("INSERT INTO quota_content (tenant_id,kind,content_id,digest,application_id,bytes_len) VALUES($1,'evidence',$2,$3,'',$4)")
                    .bind(tenant).bind(id).bind(hash).bind(n).execute(&mut *db).await.map_err(storage)?;
            }
        }
        sqlx::query("DELETE FROM quota_bytes WHERE tenant_id=$1 AND bucket=-1")
            .bind(tenant)
            .execute(&mut *db)
            .await
            .map_err(storage)?;
        sqlx::query("INSERT INTO quota_bytes(tenant_id,application_id,bucket,used)
            SELECT $1,'',-1,COALESCE(sum(bytes_len),0)::bigint FROM quota_content WHERE tenant_id=$1
            UNION ALL SELECT $1,application_id,-1,sum(bytes_len)::bigint FROM quota_content WHERE tenant_id=$1 AND application_id<>'' GROUP BY application_id")
            .bind(tenant).execute(&mut *db).await.map_err(storage)?;
        Ok(())
    }

    pub(crate) async fn recover(self: &Arc<Self>, tenant: &str) -> Result<()> {
        let pool = self.database()?;
        let ids:Vec<Uuid>=sqlx::query_scalar("SELECT ticket FROM quota_holds WHERE tenant_id=$1 AND expires_at<=clock_timestamp() AND evidence_id IS NOT NULL LIMIT 16")
            .bind(tenant).fetch_all(pool).await.map_err(storage)?;
        for id in ids {
            Ticket {
                quotas: self.clone(),
                tenant: tenant.into(),
                id,
            }
            .release()
            .await?;
        }
        Ok(())
    }

    pub(crate) async fn finish_grant(
        &self,
        tenant: &str,
        id: &str,
        hash: &str,
        n: i64,
        ticket: Uuid,
    ) -> Result<()> {
        let mut tx = self.database()?.begin().await.map_err(storage)?;
        lock(&mut tx, tenant).await?;
        let live:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM evidence_artifacts WHERE tenant_id=$1 AND evidence_id=$2 AND purged_at IS NULL)")
            .bind(tenant).bind(id).fetch_one(&mut *tx).await.map_err(storage)?;
        if live {
            quota::record(&mut tx, tenant, "evidence", id, hash, n, ticket).await?;
        }
        sqlx::query("DELETE FROM quota_holds WHERE tenant_id=$1 AND ticket=$2")
            .bind(tenant)
            .bind(ticket)
            .execute(&mut *tx)
            .await
            .map_err(storage)?;
        tx.commit().await.map_err(storage)?;
        Ok(())
    }
}

pub(crate) struct Upload {
    ticket: Ticket,
    app: String,
    day: Option<i64>,
    granted: i64,
    renewed: tokio::time::Instant,
    done: bool,
}
#[derive(sqlx::FromRow)]
struct Capacity {
    quota: String,
    available: i64,
}

impl Upload {
    pub(crate) async fn open(
        state: &Arc<AppState>,
        headers: &HeaderMap,
        declared: Option<u64>,
    ) -> std::result::Result<Self, Refusal> {
        let (tenant, app) = identity(state, headers).await?;
        state.quotas.recover(&tenant).await?;
        let ticket = Ticket {
            quotas: state.quotas.clone(),
            tenant,
            id: Uuid::new_v4(),
        };
        let mut upload = Self {
            ticket,
            app,
            day: None,
            granted: 0,
            renewed: tokio::time::Instant::now(),
            done: false,
        };
        upload.reserve(declared.unwrap_or_default(), true).await?;
        Ok(upload)
    }

    async fn reserve(&mut self, needed: u64, exact: bool) -> std::result::Result<(), Refusal> {
        let needed = i64::try_from(needed).map_err(|_| invalid())?;
        if self.day.is_some() && needed <= self.granted {
            return Ok(());
        }
        let tenant = &self.ticket.tenant;
        let pool = self.ticket.quotas.database()?;
        let mut tx = pool.begin().await.map_err(storage)?;
        lock(&mut tx, tenant).await?;
        let seconds: i64 =
            sqlx::query_scalar("SELECT floor(extract(epoch FROM clock_timestamp()))::bigint")
                .fetch_one(&mut *tx)
                .await
                .map_err(storage)?;
        let day = self.day.unwrap_or(seconds / 86400);
        sqlx::query("DELETE FROM quota_holds WHERE tenant_id=$1 AND expires_at<=clock_timestamp() AND evidence_id IS NULL")
            .bind(tenant).execute(&mut *tx).await.map_err(storage)?;
        let rows:Vec<Capacity>=sqlx::query_as("SELECT p.quota,p.ceiling-COALESCE(b.used,0)-
            COALESCE((SELECT sum(remaining)::bigint FROM quota_holds h WHERE h.tenant_id=p.tenant_id
            AND (p.application_id='' OR h.application_id=p.application_id)
            AND (p.quota=$3 OR h.day_id=$4)),0) AS available
            FROM quota_policies p LEFT JOIN quota_bytes b ON b.tenant_id=p.tenant_id AND b.application_id=p.application_id
            AND b.bucket=CASE WHEN p.quota=$3 THEN -1 ELSE $4::bigint END
            WHERE p.tenant_id=$1 AND p.application_id IN ('',$2) AND p.ceiling IS NOT NULL AND p.quota IN ($3,$5) ORDER BY p.quota")
            .bind(tenant).bind(&self.app).bind(STORED).bind(day).bind(DAY)
            .fetch_all(&mut *tx).await.map_err(storage)?;
        let delta = needed - self.granted;
        let mut grant = if exact { delta } else { delta.max(1024 * 1024) };
        for row in rows {
            if delta > 0 && delta > row.available {
                return Err(if row.quota == DAY {
                    Refusal::Limit(DAY, (86400 - seconds % 86400) as u64)
                } else {
                    Refusal::Limit(STORED, 60)
                });
            }
            grant = grant.min(row.available.max(0));
        }
        if self.day.is_none() {
            sqlx::query("INSERT INTO quota_holds(tenant_id,ticket,application_id,day_id,remaining,expires_at)
                VALUES($1,$2,$3,$4,$5,clock_timestamp()+interval '10 minutes')")
                .bind(tenant).bind(self.ticket.id).bind(&self.app).bind(day).bind(grant)
                .execute(&mut *tx).await.map_err(storage)?;
            // A commit from a previous day cannot displace today's usage.
            sqlx::query(
                "DELETE FROM quota_bytes WHERE tenant_id=$1 AND bucket>=0 AND bucket<$2::bigint-1",
            )
            .bind(tenant)
            .bind(day)
            .execute(&mut *tx)
            .await
            .map_err(storage)?;
        } else {
            let r=sqlx::query("UPDATE quota_holds SET remaining=remaining+$3,expires_at=clock_timestamp()+interval '10 minutes'
                WHERE tenant_id=$1 AND ticket=$2 AND expires_at>clock_timestamp()")
                .bind(tenant).bind(self.ticket.id).bind(grant).execute(&mut *tx).await.map_err(storage)?;
            if r.rows_affected() != 1 {
                return Err(unavailable().into());
            }
        }
        tx.commit().await.map_err(storage)?;
        self.granted += grant;
        self.renewed = tokio::time::Instant::now();
        self.day = Some(day);
        Ok(())
    }

    pub(crate) async fn grow(&mut self, needed: usize) -> std::result::Result<(), Refusal> {
        if self.renewed.elapsed() >= quota::RENEWAL {
            let Ticket { quotas, tenant, id } = &self.ticket;
            quota::extend(quotas.database()?, tenant, *id, 0).await?;
            self.renewed = tokio::time::Instant::now();
        }
        self.reserve(needed as u64, false).await
    }

    pub(crate) async fn finish(mut self) {
        // The operation already has its reply. An unavailable store leaves
        // the durable hold to recovery, never a second error after execution.
        if self.ticket.release().await.is_err() {
            tracing::warn!("upload reservation awaits recovery");
        }
        self.done = true;
    }

    pub(crate) async fn run<F: std::future::Future>(self, future: F) -> F::Output {
        let id = self.ticket.id;
        let shared = Arc::new(tokio::sync::Mutex::new(self));
        let result = quota::UPLOAD
            .scope(id, CURRENT.scope(shared.clone(), future))
            .await;
        if let Ok(upload) = Arc::try_unwrap(shared) {
            upload.into_inner().finish().await;
        }
        result
    }
}
tokio::task_local! {
    static CURRENT: Arc<tokio::sync::Mutex<Upload>>;
}

pub(crate) async fn received(len: usize) -> std::result::Result<(), Refusal> {
    if let Ok(upload) = CURRENT.try_with(Arc::clone) {
        upload.lock().await.grow(len).await?;
    }
    Ok(())
}

impl Drop for Upload {
    fn drop(&mut self) {
        if self.done {
            return;
        }
        if let Ok(rt) = tokio::runtime::Handle::try_current() {
            let ticket = self.ticket.clone();
            rt.spawn(async move {
                if ticket.release().await.is_err() {
                    tracing::warn!("cancelled upload awaits recovery");
                }
            });
        }
    }
}

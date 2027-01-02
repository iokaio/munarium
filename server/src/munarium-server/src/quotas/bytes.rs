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
use munarium_store_pg::{
    quota,
    quota_holds::{self as holds, Hold},
};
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
        let pending = holds::evidence(pool, &self.tenant, self.id)
            .await
            .map_err(storage)?;
        if let Some(e) = pending {
            if self.quotas.arrived(&self.tenant, &e).await? {
                return self
                    .quotas
                    .finish_grant(
                        &self.tenant,
                        &e.evidence_id,
                        &e.artifact_hash,
                        e.bytes_len,
                        self.id,
                    )
                    .await;
            }
        }
        holds::release(pool, &self.tenant, self.id)
            .await
            .map_err(storage)
    }
}

impl Quotas {
    async fn arrived(&self, tenant: &str, e: &holds::Evidence) -> Result<bool> {
        let hash = e.artifact_hash.trim_start_matches("sha256:");
        let key = SourceKey::new(tenant, &e.blob_path, hash)?;
        self.sources.exists(&key).await
    }

    /// Serialize a tenant's first policy with admissions. Reading metadata avoids
    /// downloading any objects. A legacy spent grant needs an existence check.
    pub(super) async fn baseline(&self, db: &mut PgConnection, tenant: &str) -> Result<()> {
        if holds::limited(&mut *db, tenant).await.map_err(storage)? {
            return Ok(());
        }
        if holds::busy(&mut *db, tenant).await.map_err(storage)? {
            return Err(KernelError::InvalidInput(
                "wait for active uploads before enabling a byte quota".into(),
            ));
        }
        let pending = holds::count_content(db, tenant).await.map_err(storage)?;
        if pending.len() > 1000 {
            return Err(KernelError::InvalidInput(
                "finish pending evidence uploads before enabling a byte quota".into(),
            ));
        }
        for e in pending {
            if self.arrived(tenant, &e).await? {
                holds::count_evidence(&mut *db, tenant, &e)
                    .await
                    .map_err(storage)?;
            }
        }
        holds::total_content(db, tenant).await.map_err(storage)
    }

    pub(crate) async fn recover(self: &Arc<Self>, tenant: &str) -> Result<()> {
        let pool = self.database()?;
        let ids = holds::unsettled(pool, tenant).await.map_err(storage)?;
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
        let live = holds::is_present(&mut *tx, tenant, id)
            .await
            .map_err(storage)?;
        if live {
            quota::record(&mut tx, tenant, "evidence", id, hash, n, ticket).await?;
        }
        holds::release(&mut *tx, tenant, ticket)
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
        let seconds = holds::seconds(&mut *tx).await.map_err(storage)?;
        let day = self.day.unwrap_or(seconds / 86400);
        let rows = holds::capacity(&mut tx, tenant, &self.app, day)
            .await
            .map_err(storage)?;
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
            let hold = Hold {
                ticket: self.ticket.id,
                app: &self.app,
                day,
                bytes: grant,
            };
            holds::open(&mut tx, tenant, &hold).await.map_err(storage)?;
        } else {
            let held = holds::extend(&mut *tx, tenant, self.ticket.id, grant)
                .await
                .map_err(storage)?;
            if !held {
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

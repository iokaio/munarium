// SPDX-License-Identifier: Apache-2.0
//! Admission and drain for writes that can outlive a database transaction.
use crate::storage_err;
use munarium_core::{KernelError, Result};
use sqlx::{PgConnection, PgPool};
use std::{future::Future, time::Duration};
use tokio::time::{sleep_until, timeout_at, Instant};
use uuid::Uuid;

pub const CAPABILITY: &str = "original-writers-v1";
pub const TRACKING: &str = "original-tracking-v1";
pub const PAUSED: &str = "original and evidence writes paused or writer lease lost";

fn paused() -> KernelError {
    KernelError::DatastoreUnavailable(PAUSED.into())
}

struct Permit {
    id: Uuid,
    tracking: bool,
    store: Option<String>,
}

tokio::task_local! {
    static WRITER: Permit;
}

// The share lock orders each registration with the pause, and lasts
// only through this statement. There is no connection held during I/O.
async fn acquire(pool: &PgPool) -> Result<Permit> {
    let id = Uuid::new_v4();
    let (tracking, store) = sqlx::query_as(
        "WITH gate AS (SELECT tracking_id,active_store FROM original_write_gate
         WHERE singleton AND pause_id IS NULL FOR SHARE)
         INSERT INTO original_writers(writer_id,expires_at,tracking_id)
         SELECT $1,clock_timestamp()+interval '60 seconds',tracking_id FROM gate
         RETURNING tracking_id IS NOT NULL,(SELECT active_store FROM gate)",
    )
    .bind(id)
    .fetch_optional(pool)
    .await
    .map_err(storage_err)?
    .ok_or_else(paused)?;
    Ok(Permit {
        id,
        tracking,
        store,
    })
}

// Use the time before sending, so a delayed response never extends
// the local deadline beyond what the database granted.
async fn renew(pool: &PgPool, id: Uuid, mut start: Instant) -> KernelError {
    let mut next = start + Duration::from_secs(15);
    loop {
        let deadline = start + Duration::from_secs(60);
        sleep_until(next.min(deadline)).await;
        let sent = Instant::now();
        if sent >= deadline {
            return paused();
        }
        let update = sqlx::query(
            "UPDATE original_writers SET expires_at=clock_timestamp()+interval '60 seconds'
          WHERE writer_id=$1 AND expires_at>clock_timestamp()",
        )
        .bind(id)
        .execute(pool);
        match timeout_at(deadline.min(sent + Duration::from_secs(20)), update).await {
            Ok(Ok(result)) => {
                if result.rows_affected() != 1 {
                    return paused();
                }
                start = sent;
                next = start + Duration::from_secs(15);
            }
            // A transient pool or statement failure does not revoke a lease.
            Ok(Err(_)) | Err(_) => next = Instant::now() + Duration::from_secs(1),
        }
    }
}

/// Scope the entire operation, including grant spend, byte transfer and
/// publication. A batch and its nested writes share a single admission.
pub async fn run<T, E>(
    pool: Option<&PgPool>,
    work: impl Future<Output = std::result::Result<T, E>>,
) -> std::result::Result<T, E>
where
    E: From<KernelError>,
{
    let Some(pool) = pool else { return work.await };
    if WRITER.try_with(|_| ()).is_ok() {
        return work.await;
    }
    let start = Instant::now();
    let permit = acquire(pool).await?;
    let id = permit.id;
    let result = tokio::select! {
        biased;
        lost=renew(pool,id,start)=>return Err(lost.into()),
        result=WRITER.scope(permit,work)=>result
    };
    // Cancellation or failed release leaves a bounded lease. A lost
    // acknowledgement must not turn a successful publication into a retry.
    let _ = sqlx::query("DELETE FROM original_writers WHERE writer_id=$1")
        .bind(id)
        .execute(pool)
        .await;
    result
}

/// Recheck after waits and before mutating a non-transactional store.
/// A stalled task must not start another object after losing its lease.
pub async fn before_io(
    pool: Option<&PgPool>,
    key: &munarium_core::sources::SourceKey,
    store: &str,
) -> Result<()> {
    let Some(pool) = pool else { return Ok(()) };
    let (id, tracking) = WRITER
        .try_with(|p| {
            p.store
                .as_deref()
                .is_none_or(|s| s == store)
                .then_some((p.id, p.tracking))
        })
        .ok()
        .flatten()
        .ok_or_else(paused)?;
    // A lease keeps its admission mode. A move waits for earlier leases,
    // so the ordinary path needs only the original read of the deadline.
    let live: bool = if !tracking {
        sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM original_writers
            WHERE writer_id=$1 AND expires_at>clock_timestamp())",
        )
        .bind(id)
        .fetch_one(pool)
        .await
        .map_err(storage_err)?
    } else {
        // The insert and lease check commit together before any external write.
        // The deletion trigger invalidates the path again on release or expiry.
        sqlx::query_scalar(
            "WITH writer AS (
            SELECT writer_id,tracking_id FROM original_writers
             WHERE writer_id=$1 AND expires_at>clock_timestamp() FOR KEY SHARE
         ), tracked AS (
            INSERT INTO original_writer_paths(writer_id,move_id,tenant_id,path)
            SELECT writer_id,tracking_id,$2,$3 FROM writer WHERE tracking_id IS NOT NULL
            ON CONFLICT DO NOTHING
         ) SELECT EXISTS(SELECT FROM writer)",
        )
        .bind(id)
        .bind(&key.tenant)
        .bind(&key.path)
        .fetch_one(pool)
        .await
        .map_err(storage_err)?
    };
    if live {
        Ok(())
    } else {
        Err(paused())
    }
}

/// Check inside the publishing transaction. Expiry cleanup must wait for
/// this transaction to end. Renewals can still extend the same row.
pub async fn pin(tx: &mut PgConnection) -> Result<()> {
    let valid = if let Ok(id) = WRITER.try_with(|permit| permit.id) {
        sqlx::query(
            "SELECT true FROM original_writers
          WHERE writer_id=$1 AND expires_at>clock_timestamp() FOR KEY SHARE",
        )
        .bind(id)
        .fetch_optional(tx)
        .await
        .map_err(storage_err)?
        .is_some()
    } else {
        // Direct, database-only operations take the gate for their transaction.
        open(tx).await?
    };
    if valid {
        Ok(())
    } else {
        Err(paused())
    }
}

pub(crate) async fn open(tx: &mut PgConnection) -> Result<bool> {
    Ok(sqlx::query(
        "SELECT FROM original_write_gate WHERE singleton AND pause_id IS NULL FOR SHARE",
    )
    .fetch_optional(tx)
    .await
    .map_err(storage_err)?
    .is_some())
}

#[derive(Clone, Copy)]
pub enum Action {
    Pause(Uuid),
    Status,
    Resume(Uuid),
}

/// Repeating pause with the same id polls the drain. A different operator
/// cannot resume an unrelated pause. No polling holds a transaction open.
pub async fn control(pool: &PgPool, action: Action) -> Result<(Option<Uuid>, i64)> {
    let mut tx = pool.begin().await.map_err(storage_err)?;
    // Queue behind current registrations. New share locks must not
    // continually join them ahead of the operator.
    sqlx::query("LOCK TABLE original_write_gate IN EXCLUSIVE MODE")
        .execute(&mut *tx)
        .await
        .map_err(storage_err)?;
    let mut current: Option<Uuid> =
        sqlx::query_scalar("SELECT pause_id FROM original_write_gate WHERE singleton FOR UPDATE")
            .fetch_one(&mut *tx)
            .await
            .map_err(storage_err)?;
    let requested = match action {
        Action::Pause(id) if current.is_none() || current == Some(id) => {
            if sqlx::query_scalar::<_,bool>("SELECT tracking_id IS NOT NULL AND tracking_id<>$1 FROM original_write_gate WHERE singleton")
                .bind(id).fetch_one(&mut *tx).await.map_err(storage_err)?{
                return Err(KernelError::InvalidInput("another move is tracking original writes".into()))
            }
            let old: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT FROM server_replica_heartbeats
               WHERE expires_at>statement_timestamp()-make_interval(secs=>$1::double precision)
                 AND NOT ($2=ANY(capabilities)))",
            )
            .bind(crate::fleet::UNCONFIRMED_SECS as f64)
            .bind(CAPABILITY)
            .fetch_one(&mut *tx)
            .await
            .map_err(storage_err)?;
            if old {
                return Err(KernelError::InvalidInput(
                    "older or unconfirmed Server cannot drain original writes".into(),
                ));
            }
            Some(id)
        }
        Action::Resume(id) if current == Some(id) => {
            if sqlx::query_scalar::<_, bool>(
                "SELECT tracking_id IS NOT NULL OR restore_owner IS NOT NULL FROM original_write_gate WHERE singleton",
            )
            .fetch_one(&mut *tx)
            .await
            .map_err(storage_err)?
            {
                return Err(KernelError::InvalidInput(
                    "finish the restore or resolve the live move before resuming".into(),
                ));
            }
            None
        }
        Action::Status => current,
        _ => {
            return Err(KernelError::InvalidInput(
                "wrong original write pause identifier".into(),
            ))
        }
    };
    if requested != current {
        sqlx::query("UPDATE original_write_gate SET pause_id=$1 WHERE singleton")
            .bind(requested)
            .execute(&mut *tx)
            .await
            .map_err(storage_err)?;
        current = requested;
    }
    sqlx::query("DELETE FROM original_writers WHERE expires_at<=clock_timestamp()")
        .execute(&mut *tx)
        .await
        .map_err(storage_err)?;
    let remaining = sqlx::query_scalar("SELECT count(*) FROM original_writers")
        .fetch_one(&mut *tx)
        .await
        .map_err(storage_err)?;
    tx.commit().await.map_err(storage_err)?;
    Ok((current, remaining))
}

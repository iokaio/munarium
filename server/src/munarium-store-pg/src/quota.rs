// SPDX-License-Identifier: Apache-2.0
//! Convert reserved bytes to committed use in the content transaction.
//! Deleting an object only affects its stored balance, never its intake day.

use munarium_core::{KernelError, Result};
use sqlx::PgConnection;
use uuid::Uuid;

/// The names of the quotas.
pub const MINUTE: &str = "requests_per_minute";
pub const DAY: &str = "ingested_bytes_per_day";
pub const STORED: &str = "stored_bytes";

tokio::task_local! {
    /// Set by the transport for the lifetime of a checked upload. The
    /// tenant is matched again in SQL before the ticket can be spent.
    pub static UPLOAD: Uuid;
}

pub fn current() -> Option<Uuid> {
    UPLOAD.try_with(|ticket| *ticket).ok()
}

fn storage(_: sqlx::Error) -> KernelError {
    KernelError::Storage("quota accounting unavailable".into())
}

pub async fn lock(db: &mut PgConnection, tenant: &str) -> Result<()> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('quotas/' || $1,0))")
        .bind(tenant)
        .execute(db)
        .await
        .map_err(storage)?;
    Ok(())
}

/// What a Server still holds for one subject of the minute quota.
#[derive(Debug, Clone, Copy)]
pub struct Held {
    pub minute: i64,
    pub revision: i64,
    pub left: i64,
}

/// One policy after a refill. A grant of 0 keeps what the Server holds.
#[derive(Debug, PartialEq, sqlx::FromRow)]
pub struct Refill {
    pub application_id: String,
    pub revision: i64,
    pub minute: i64,
    pub seconds: i64,
    pub granted: i64,
    pub refused: bool,
}

/// Draw new blocks for the tenant and the application in one statement
/// (migration 0159). Read all rows: a failed commit is only reported after them.
pub async fn refill(
    db: &mut PgConnection,
    tenant: &str,
    app: &str,
    of_tenant: Option<Held>,
    of_app: Option<Held>,
) -> std::result::Result<Vec<Refill>, sqlx::Error> {
    let mut query = sqlx::query_as(
        "SELECT application_id,revision,minute,seconds,granted,refused
         FROM quota_draw($1,$2,$3,$4,$5,$6,$7,$8)",
    )
    .bind(tenant)
    .bind(app);
    for held in [of_tenant, of_app] {
        query = query
            .bind(held.map(|h| h.minute))
            .bind(held.map(|h| h.revision))
            .bind(held.map(|h| h.left));
    }
    query.fetch_all(db).await
}

/// Whether a tenant outside `configured` has a quota. Its operator would be
/// unknown to this Server.
pub async fn outside(db: &mut PgConnection, configured: &[String]) -> Result<bool> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM quota_policies WHERE ceiling IS NOT NULL AND NOT (tenant_id=ANY($1)))",
    )
    .bind(configured)
    .fetch_one(db)
    .await
    .map_err(storage)
}

/// Check the lease again before writing an object, including when the
/// complete stream fit the original reservation. The metadata transaction
/// still validates the ticket on conversion.
pub async fn renew(pool: &sqlx::PgPool, tenant: &str, bytes: usize) -> Result<()> {
    match current() {
        Some(ticket) => extend(pool, tenant, ticket, bytes).await,
        None => Ok(()),
    }
}

/// Keep the hold of an upload that takes longer than its lease.
pub async fn extend(pool: &sqlx::PgPool, tenant: &str, ticket: Uuid, bytes: usize) -> Result<()> {
    let n =
        i64::try_from(bytes).map_err(|_| KernelError::InvalidInput("upload too large".into()))?;
    let result = sqlx::query(
        "UPDATE quota_holds SET expires_at=clock_timestamp()+interval '10 minutes'
            WHERE tenant_id=$1 AND ticket=$2 AND remaining>=$3 AND expires_at>clock_timestamp()",
    )
    .bind(tenant)
    .bind(ticket)
    .bind(n)
    .execute(pool)
    .await
    .map_err(storage)?;
    if result.rows_affected() != 1 {
        return Err(KernelError::Storage("upload reservation expired".into()));
    }
    Ok(())
}

/// Well below the ten minutes of a hold.
pub const RENEWAL: std::time::Duration = std::time::Duration::from_secs(60);

/// Keep the hold while a large original is copied to its store. The metadata
/// transaction checks the hold again, so a failed renewal decides nothing.
pub async fn during<T>(
    pool: &sqlx::PgPool,
    tenant: &str,
    bytes: usize,
    work: impl std::future::Future<Output = Result<T>>,
) -> Result<T> {
    renew(pool, tenant, bytes).await?;
    let mut work = std::pin::pin!(work);
    loop {
        tokio::select! {
            result = &mut work => return result,
            () = tokio::time::sleep(RENEWAL) => {
                let _ = renew(pool, tenant, bytes).await;
            }
        }
    }
}

async fn adjust(
    db: &mut PgConnection,
    tenant: &str,
    app: &str,
    bucket: i64,
    delta: i64,
) -> Result<()> {
    if delta == 0 {
        return Ok(());
    }
    sqlx::query(
        "INSERT INTO quota_bytes (tenant_id,application_id,bucket,used)
        SELECT $1,subject,$3,greatest(0,$4::bigint)
        FROM (SELECT '' AS subject UNION SELECT $2::text) subjects
        ON CONFLICT (tenant_id,application_id,bucket)
        DO UPDATE SET used=quota_bytes.used+$4",
    )
    .bind(tenant)
    .bind(app)
    .bind(bucket)
    .bind(delta)
    .execute(db)
    .await
    .map_err(storage)?;
    Ok(())
}

pub async fn forget(db: &mut PgConnection, tenant: &str, kind: &str, id: &str) -> Result<()> {
    lock(db, tenant).await?;
    let old: Option<(String, i64)> = sqlx::query_as(
        "DELETE FROM quota_content
        WHERE tenant_id=$1 AND kind=$2 AND content_id=$3 RETURNING application_id,bytes_len",
    )
    .bind(tenant)
    .bind(kind)
    .bind(id)
    .fetch_optional(&mut *db)
    .await
    .map_err(storage)?;
    if let Some((owner, bytes)) = old {
        adjust(db, tenant, &owner, -1, -bytes).await?;
    }
    Ok(())
}

/// A later failure in the caller's transaction rolls this conversion back.
/// The tenant lock also serializes the baseline scan and the purge path.
pub async fn record(
    db: &mut PgConnection,
    tenant: &str,
    kind: &str,
    id: &str,
    digest: &str,
    bytes: i64,
    ticket: Uuid,
) -> Result<()> {
    lock(db, tenant).await?;
    let existing: Option<String> = sqlx::query_scalar(
        "SELECT digest FROM quota_content
        WHERE tenant_id=$1 AND kind=$2 AND content_id=$3",
    )
    .bind(tenant)
    .bind(kind)
    .bind(id)
    .fetch_optional(&mut *db)
    .await
    .map_err(storage)?;
    if existing.as_deref() == Some(digest) {
        return Ok(());
    }
    let (app, day): (String, i64) = sqlx::query_as(
        "UPDATE quota_holds SET remaining=remaining-$3
        WHERE tenant_id=$1 AND ticket=$2 AND remaining >= $3 AND
        (expires_at>clock_timestamp() OR evidence_id=$4)
        RETURNING application_id,day_id",
    )
    .bind(tenant)
    .bind(ticket)
    .bind(bytes)
    .bind(id)
    .fetch_optional(&mut *db)
    .await
    .map_err(storage)?
    .ok_or_else(|| KernelError::Storage("upload reservation expired".into()))?;
    if existing.is_some() {
        forget(db, tenant, kind, id).await?;
    }
    sqlx::query(
        "INSERT INTO quota_content(tenant_id,kind,content_id,digest,application_id,bytes_len)
        VALUES($1,$2,$3,$4,$5,$6)",
    )
    .bind(tenant)
    .bind(kind)
    .bind(id)
    .bind(digest)
    .bind(&app)
    .bind(bytes)
    .execute(&mut *db)
    .await
    .map_err(storage)?;
    adjust(db, tenant, &app, -1, bytes).await?;
    adjust(db, tenant, &app, day, bytes).await
}

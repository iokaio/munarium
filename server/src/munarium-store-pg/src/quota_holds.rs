// SPDX-License-Identifier: Apache-2.0
//! Bytes reserved for uploads that run, and the first count of the bytes that
//! a tenant has stored. The conversion of a hold is in [`crate::quota`].
//!
//! The functions return the error of the database, so that the caller can log
//! its code and answer with its own text.

use crate::quota::{DAY, STORED};
use sqlx::{PgConnection, PgExecutor};
use uuid::Uuid;

/// Evidence whose object may have arrived without being counted.
#[derive(sqlx::FromRow)]
pub struct Evidence {
    pub evidence_id: String,
    pub blob_path: String,
    pub artifact_hash: String,
    pub bytes_len: i64,
}

/// The evidence that the upload with this ticket belongs to.
pub async fn evidence(
    db: impl PgExecutor<'_>,
    tenant: &str,
    ticket: Uuid,
) -> sqlx::Result<Option<Evidence>> {
    sqlx::query_as(
        "SELECT e.evidence_id,e.blob_path,e.artifact_hash,e.bytes_len FROM quota_holds h JOIN evidence_artifacts e USING(tenant_id,evidence_id)
            WHERE h.tenant_id=$1 AND h.ticket=$2 AND e.purged_at IS NULL",
    )
    .bind(tenant)
    .bind(ticket)
    .fetch_optional(db)
    .await
}

pub async fn is_present(
    db: impl PgExecutor<'_>,
    tenant: &str,
    evidence_id: &str,
) -> sqlx::Result<bool> {
    sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM evidence_artifacts WHERE tenant_id=$1 AND evidence_id=$2 AND purged_at IS NULL)",
    )
    .bind(tenant)
    .bind(evidence_id)
    .fetch_one(db)
    .await
}

pub async fn release(db: impl PgExecutor<'_>, tenant: &str, ticket: Uuid) -> sqlx::Result<()> {
    sqlx::query("DELETE FROM quota_holds WHERE tenant_id=$1 AND ticket=$2")
        .bind(tenant)
        .bind(ticket)
        .execute(db)
        .await?;
    Ok(())
}

/// Up to 16 expired holds for evidence. Their objects may have arrived.
pub async fn unsettled(db: impl PgExecutor<'_>, tenant: &str) -> sqlx::Result<Vec<Uuid>> {
    sqlx::query_scalar(
        "SELECT ticket FROM quota_holds WHERE tenant_id=$1 AND expires_at<=clock_timestamp() AND evidence_id IS NOT NULL LIMIT 16",
    )
    .bind(tenant)
    .fetch_all(db)
    .await
}

/// Whether the tenant or one of its applications has a limit of bytes.
pub async fn limited(db: impl PgExecutor<'_>, tenant: &str) -> sqlx::Result<bool> {
    sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM quota_policies WHERE tenant_id=$1 AND quota IN ($2,$3) AND ceiling IS NOT NULL)",
    )
    .bind(tenant)
    .bind(DAY)
    .bind(STORED)
    .fetch_one(db)
    .await
}

/// Whether an upload of the tenant runs or is not settled.
pub async fn busy(db: impl PgExecutor<'_>, tenant: &str) -> sqlx::Result<bool> {
    sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM quota_holds WHERE tenant_id=$1 AND (expires_at>clock_timestamp() OR evidence_id IS NOT NULL))",
    )
    .bind(tenant)
    .fetch_one(db)
    .await
}

/// Count all committed content from its records. Returns up to 1001 pending
/// evidence uploads whose objects may have arrived. Each statement of this
/// transaction may then take five seconds.
pub async fn count_content(db: &mut PgConnection, tenant: &str) -> sqlx::Result<Vec<Evidence>> {
    sqlx::query("SET LOCAL statement_timeout='5s'")
        .execute(&mut *db)
        .await?;
    sqlx::query(
        "DELETE FROM quota_content c WHERE c.tenant_id=$1 AND (
            (kind='source' AND NOT EXISTS(SELECT 1 FROM sources s LEFT JOIN source_retention r USING(tenant_id,source_id)
             WHERE s.tenant_id=c.tenant_id AND s.source_id=c.content_id AND s.content_hash=c.digest AND r.cleanup_state IS DISTINCT FROM 'completed'))
            OR (kind='evidence' AND NOT EXISTS(SELECT 1 FROM evidence_artifacts e WHERE e.tenant_id=c.tenant_id AND e.evidence_id=c.content_id AND e.purged_at IS NULL)))",
    )
    .bind(tenant)
    .execute(&mut *db)
    .await?;
    sqlx::query(
        "INSERT INTO quota_content(tenant_id,kind,content_id,digest,application_id,bytes_len)
            SELECT s.tenant_id,'source',s.source_id,s.content_hash,'',s.bytes_len FROM sources s LEFT JOIN source_retention r USING(tenant_id,source_id)
            WHERE s.tenant_id=$1 AND r.cleanup_state IS DISTINCT FROM 'completed'
            UNION ALL SELECT tenant_id,'evidence',evidence_id,artifact_hash,'',bytes_len FROM evidence_artifacts
            WHERE tenant_id=$1 AND state='committed' AND purged_at IS NULL ON CONFLICT DO NOTHING",
    )
    .bind(tenant)
    .execute(&mut *db)
    .await?;
    sqlx::query_as(
        "SELECT e.evidence_id,e.blob_path,e.artifact_hash,e.bytes_len FROM evidence_artifacts e
            WHERE tenant_id=$1 AND state='pending' AND EXISTS(SELECT 1 FROM evidence_grants g WHERE g.tenant_id=e.tenant_id AND g.evidence_id=e.evidence_id AND used_at IS NOT NULL)
            AND NOT EXISTS(SELECT 1 FROM quota_content c WHERE c.tenant_id=e.tenant_id AND kind='evidence' AND content_id=e.evidence_id) LIMIT 1001",
    )
    .bind(tenant)
    .fetch_all(db)
    .await
}

pub async fn count_evidence(
    db: impl PgExecutor<'_>,
    tenant: &str,
    evidence: &Evidence,
) -> sqlx::Result<()> {
    sqlx::query("INSERT INTO quota_content (tenant_id,kind,content_id,digest,application_id,bytes_len) VALUES($1,'evidence',$2,$3,'',$4)")
        .bind(tenant)
        .bind(&evidence.evidence_id)
        .bind(&evidence.artifact_hash)
        .bind(evidence.bytes_len)
        .execute(db)
        .await?;
    Ok(())
}

/// Add up the counted content of the tenant and of each application.
pub async fn total_content(db: &mut PgConnection, tenant: &str) -> sqlx::Result<()> {
    sqlx::query("DELETE FROM quota_bytes WHERE tenant_id=$1 AND bucket=-1")
        .bind(tenant)
        .execute(&mut *db)
        .await?;
    sqlx::query(
        "INSERT INTO quota_bytes(tenant_id,application_id,bucket,used)
            SELECT $1,'',-1,COALESCE(sum(bytes_len),0)::bigint FROM quota_content WHERE tenant_id=$1
            UNION ALL SELECT $1,application_id,-1,sum(bytes_len)::bigint FROM quota_content WHERE tenant_id=$1 AND application_id<>'' GROUP BY application_id",
    )
    .bind(tenant)
    .execute(db)
    .await?;
    Ok(())
}

/// The seconds of the database since 1970.
pub async fn seconds(db: impl PgExecutor<'_>) -> sqlx::Result<i64> {
    sqlx::query_scalar("SELECT floor(extract(epoch FROM clock_timestamp()))::bigint")
        .fetch_one(db)
        .await
}

/// What a limit still allows, less all holds.
#[derive(sqlx::FromRow)]
pub struct Capacity {
    pub quota: String,
    pub available: i64,
}

/// Remove expired holds and read what the limits of the tenant and of the
/// application allow on this day. A limit that is not set has no row.
pub async fn capacity(
    db: &mut PgConnection,
    tenant: &str,
    app: &str,
    day: i64,
) -> sqlx::Result<Vec<Capacity>> {
    sqlx::query("DELETE FROM quota_holds WHERE tenant_id=$1 AND expires_at<=clock_timestamp() AND evidence_id IS NULL")
        .bind(tenant)
        .execute(&mut *db)
        .await?;
    sqlx::query_as(
        "SELECT p.quota,p.ceiling-COALESCE(b.used,0)-
            COALESCE((SELECT sum(remaining)::bigint FROM quota_holds h WHERE h.tenant_id=p.tenant_id
            AND (p.application_id='' OR h.application_id=p.application_id)
            AND (p.quota=$3 OR h.day_id=$4)),0) AS available
            FROM quota_policies p LEFT JOIN quota_bytes b ON b.tenant_id=p.tenant_id AND b.application_id=p.application_id
            AND b.bucket=CASE WHEN p.quota=$3 THEN -1 ELSE $4::bigint END
            WHERE p.tenant_id=$1 AND p.application_id IN ('',$2) AND p.ceiling IS NOT NULL AND p.quota IN ($3,$5) ORDER BY p.quota",
    )
    .bind(tenant)
    .bind(app)
    .bind(STORED)
    .bind(day)
    .bind(DAY)
    .fetch_all(db)
    .await
}

pub struct Hold<'a> {
    pub ticket: Uuid,
    pub app: &'a str,
    pub day: i64,
    pub bytes: i64,
}

/// Open a hold for ten minutes and remove the daily totals that no upload can
/// still use.
pub async fn open(db: &mut PgConnection, tenant: &str, hold: &Hold<'_>) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO quota_holds(tenant_id,ticket,application_id,day_id,remaining,expires_at)
                VALUES($1,$2,$3,$4,$5,clock_timestamp()+interval '10 minutes')",
    )
    .bind(tenant)
    .bind(hold.ticket)
    .bind(hold.app)
    .bind(hold.day)
    .bind(hold.bytes)
    .execute(&mut *db)
    .await?;
    // A commit from a previous day cannot displace today's usage.
    sqlx::query("DELETE FROM quota_bytes WHERE tenant_id=$1 AND bucket>=0 AND bucket<$2::bigint-1")
        .bind(tenant)
        .bind(hold.day)
        .execute(db)
        .await?;
    Ok(())
}

/// Add bytes to a hold and keep it for ten more minutes. False if it expired.
pub async fn extend(
    db: impl PgExecutor<'_>,
    tenant: &str,
    ticket: Uuid,
    bytes: i64,
) -> sqlx::Result<bool> {
    let held = sqlx::query(
        "UPDATE quota_holds SET remaining=remaining+$3,expires_at=clock_timestamp()+interval '10 minutes'
                WHERE tenant_id=$1 AND ticket=$2 AND expires_at>clock_timestamp()",
    )
    .bind(tenant)
    .bind(ticket)
    .bind(bytes)
    .execute(db)
    .await?;
    Ok(held.rows_affected() == 1)
}

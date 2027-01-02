// SPDX-License-Identifier: Apache-2.0
//! Multipart bulk manifests. Session rows are separate from bulk_uploads,
//! where a pre-manifest server would mistake a partial list for a sealed one.
pub mod single_manifest;

use crate::storage_err;
use munarium_core::{KernelError, Result};
use sqlx::{PgConnection, PgPool};

/// Bound statement size for both bulk upload protocols.
pub const BULK_SQL_CHUNK: usize = 5_000;
/// Validated path, normalized SHA-256, byte length, media type and the
/// document date if one was stated.
pub type ManifestFile = (String, String, i64, String, Option<String>);

fn invalid(message: impl Into<String>) -> KernelError {
    KernelError::InvalidInput(message.into())
}

fn missing(id: &str) -> KernelError {
    KernelError::NotFound {
        kind: "bulk upload session",
        id: id.into(),
    }
}

// Expire on access as well as at open. A separate statement makes expiry
// durable even when the requested operation is refused and rolls back.
pub async fn expire(pool: &sqlx::PgPool, tenant: &str, id: Option<&str>) -> Result<()> {
    sqlx::query(
        "UPDATE bulk_manifests SET status='expired'
        WHERE tenant_id=$1 AND ($2::text IS NULL OR bulk_id=$2)
        AND status IN ('collecting','open') AND expires_at < now()",
    )
    .bind(tenant)
    .bind(id)
    .execute(pool)
    .await
    .map_err(storage_err)?;
    Ok(())
}

// Claim just one abandoned list and delete at most one batch from each
// table. Never cascade through a million files or touch sealed history.
async fn cleanup(db: &mut PgConnection, tenant: &str) -> Result<()> {
    let id: Option<String> = sqlx::query_scalar("SELECT bulk_id FROM bulk_manifests
        WHERE tenant_id=$1 AND status IN ('cancelled','expired') AND sealed_at IS NULL AND NOT cleaned
        ORDER BY created_at LIMIT 1 FOR UPDATE SKIP LOCKED")
        .bind(tenant).fetch_optional(&mut *db).await.map_err(storage_err)?;
    let Some(id) = id else { return Ok(()) };
    let mut done = true;
    for table in ["bulk_upload_files", "bulk_manifest_parts"] {
        let count = sqlx::query(&format!(
            "DELETE FROM {table} WHERE ctid IN
            (SELECT ctid FROM {table} WHERE tenant_id=$1 AND bulk_id=$2 LIMIT $3)"
        ))
        .bind(tenant)
        .bind(&id)
        .bind(BULK_SQL_CHUNK as i64)
        .execute(&mut *db)
        .await
        .map_err(storage_err)?
        .rows_affected();
        done &= count < BULK_SQL_CHUNK as u64;
    }
    if done {
        sqlx::query("UPDATE bulk_manifests SET cleaned=true WHERE tenant_id=$1 AND bulk_id=$2")
            .bind(tenant)
            .bind(id)
            .execute(db)
            .await
            .map_err(storage_err)?;
    }
    Ok(())
}

/// Serialize the four-slot check with creation for this tenant. Commit a
/// cleanup batch even when the caller cannot start a new list yet.
pub async fn open(
    pool: &PgPool,
    tenant: &str,
    id: &str,
    uid: &str,
    label: Option<&str>,
    total: i32,
) -> Result<bool> {
    expire(pool, tenant, None).await?;
    let mut tx = pool.begin().await.map_err(storage_err)?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('bulk-manifest/' || $1,0))")
        .bind(tenant)
        .execute(&mut *tx)
        .await
        .map_err(storage_err)?;
    cleanup(&mut tx, tenant).await?;
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM bulk_manifests WHERE tenant_id=$1 AND status='collecting'",
    )
    .bind(tenant)
    .fetch_one(&mut *tx)
    .await
    .map_err(storage_err)?;
    if count >= 4 {
        tx.commit().await.map_err(storage_err)?;
        return Ok(false);
    }
    sqlx::query("INSERT INTO bulk_manifests (tenant_id,bulk_id,label,total,created_by) VALUES ($1,$2,$3,$4,$5)")
        .bind(tenant).bind(id).bind(label).bind(total).bind(uid)
        .execute(&mut *tx).await.map_err(storage_err)?;
    tx.commit().await.map_err(storage_err)?;
    Ok(true)
}

pub struct Header {
    pub status: String,
    pub total: i32,
    pub received: i32,
    next_part: i32,
}

pub async fn locked(db: &mut PgConnection, tenant: &str, id: &str) -> Result<Header> {
    let (status, total, received, next_part, lapsed): (String, i32, i32, i32, bool) =
        sqlx::query_as(
            "SELECT status,total,received,next_part,expires_at < clock_timestamp()
         FROM bulk_manifests WHERE tenant_id=$1 AND bulk_id=$2 FOR UPDATE",
        )
        .bind(tenant)
        .bind(id)
        .fetch_optional(db)
        .await
        .map_err(storage_err)?
        .ok_or_else(|| missing(id))?;
    if status == "expired" || (lapsed && matches!(status.as_str(), "collecting" | "open")) {
        return Err(invalid(format!("bulk session {id} is expired")));
    }
    Ok(Header {
        status,
        total,
        received,
        next_part,
    })
}

pub async fn close(pool: &PgPool, tenant: &str, id: &str, cancel: bool) -> Result<Header> {
    expire(pool, tenant, Some(id)).await?;
    let mut tx = pool.begin().await.map_err(storage_err)?;
    let h = locked(&mut tx, tenant, id).await?;
    let status = if cancel { "cancelled" } else { "open" };
    if h.status == status || (!cancel && h.status == "completed") {
        return Ok(h);
    }
    if h.status != "collecting" {
        return Err(invalid(format!("bulk session {id} is {}", h.status)));
    }
    if cancel {
        sqlx::query(
            "UPDATE bulk_manifests SET status='cancelled' WHERE tenant_id=$1 AND bulk_id=$2",
        )
        .bind(tenant)
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(storage_err)?;
        cleanup(&mut tx, tenant).await?;
    } else {
        if h.received != h.total {
            return Err(invalid(format!(
                "manifest declares {} documents but received {}",
                h.total, h.received
            )));
        }
        sqlx::query(
            "UPDATE bulk_manifests SET status='open',sealed_at=clock_timestamp(),
            expires_at=clock_timestamp()+interval '7 days' WHERE tenant_id=$1 AND bulk_id=$2",
        )
        .bind(tenant)
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(storage_err)?;
    }
    tx.commit().await.map_err(storage_err)?;
    Ok(Header {
        status: status.into(),
        ..h
    })
}

/// The caller supplies validated entries and determines whether an unbound
/// source still needs collection binding. The receipt, file rows and header
/// advance together, or a retry observes none of them.
pub async fn append(
    pool: &PgPool,
    tenant: &str,
    id: &str,
    number: i32,
    fingerprint: &str,
    entries: &[ManifestFile],
    no_targets: impl Fn(&str, &str, &str) -> bool,
) -> Result<Header> {
    let mut tx = pool.begin().await.map_err(storage_err)?;
    let h = locked(&mut tx, tenant, id).await?;
    if h.status == "cancelled" {
        return Err(invalid(format!("bulk session {id} is cancelled")));
    }
    if number > 0 && number < h.next_part {
        let prior: String = sqlx::query_scalar(
            "SELECT digest FROM bulk_manifest_parts WHERE tenant_id=$1 AND bulk_id=$2 AND part=$3",
        )
        .bind(tenant)
        .bind(id)
        .bind(number)
        .fetch_one(&mut *tx)
        .await
        .map_err(storage_err)?;
        if prior != fingerprint {
            return Err(invalid(format!(
                "manifest part {number} differs from the accepted part. Start a new session"
            )));
        }
        return Ok(h);
    }
    if h.status != "collecting" {
        return Err(invalid(format!("bulk session {id} is {}", h.status)));
    }
    if number != h.next_part {
        return Err(invalid(format!(
            "expected part {}, received {number}",
            h.next_part
        )));
    }
    let received = h.received + entries.len() as i32;
    if received > h.total {
        return Err(invalid(format!(
            "manifest declares {} documents but would receive {received}",
            h.total
        )));
    }
    let mut skipped = 0i32;
    for batch in entries.chunks(BULK_SQL_CHUNK) {
        let names: Vec<_> = batch.iter().map(|e| e.0.as_str()).collect();
        let prior: Option<String> = sqlx::query_scalar(
            "SELECT filename FROM bulk_upload_files
            WHERE tenant_id=$1 AND bulk_id=$2 AND filename=ANY($3) LIMIT 1",
        )
        .bind(tenant)
        .bind(id)
        .bind(&names)
        .fetch_optional(&mut *tx)
        .await
        .map_err(storage_err)?;
        if let Some(name) = prior {
            return Err(invalid(format!("manifest lists '{name}' more than once")));
        }
        let existing: Vec<(String, String, Option<String>, bool)> = sqlx::query_as(
            "SELECT s.filename,s.content_hash,to_char(s.document_date,'YYYY-MM-DD'),EXISTS(SELECT FROM collection_sources c
                WHERE c.tenant_id=s.tenant_id AND c.source_id=s.source_id)
             FROM sources s WHERE s.tenant_id=$1 AND s.filename=ANY($2)",
        )
        .bind(tenant)
        .bind(&names)
        .fetch_all(&mut *tx)
        .await
        .map_err(storage_err)?;
        let by_name: std::collections::HashMap<_, _> = existing
            .into_iter()
            .map(|(name, sha, date, bound)| (name, (sha, date, bound)))
            .collect();
        let mut insert = sqlx::QueryBuilder::new(
            "INSERT INTO bulk_upload_files
             (tenant_id,bulk_id,filename,sha256,bytes_len,media_type,document_date,status) ",
        );
        insert.push_values(batch, |mut b, (name, sha, len, media, date)| {
            let present = by_name.get(name).is_some_and(|(current, dated, bound)| {
                current == sha && dated == date && (*bound || no_targets(name, media, sha))
            });
            skipped += i32::from(present);
            b.push_bind(tenant)
                .push_bind(id)
                .push_bind(name)
                .push_bind(sha)
                .push_bind(len)
                .push_bind(media)
                .push_bind(date)
                .push_unseparated("::text::date")
                .push_bind(if present {
                    "skipped_existing"
                } else {
                    "pending"
                });
        });
        insert
            .build()
            .execute(&mut *tx)
            .await
            .map_err(storage_err)?;
    }
    sqlx::query("INSERT INTO bulk_manifest_parts (tenant_id,bulk_id,part,entries,digest) VALUES ($1,$2,$3,$4,$5)")
        .bind(tenant).bind(id).bind(number).bind(entries.len() as i32).bind(fingerprint)
        .execute(&mut *tx).await.map_err(storage_err)?;
    sqlx::query("UPDATE bulk_manifests SET received=$3, next_part=next_part+1, skipped_existing=skipped_existing+$4
        WHERE tenant_id=$1 AND bulk_id=$2")
        .bind(tenant).bind(id).bind(received).bind(skipped).execute(&mut *tx).await.map_err(storage_err)?;
    tx.commit().await.map_err(storage_err)?;
    Ok(Header {
        received,
        next_part: h.next_part + 1,
        ..h
    })
}

pub async fn needed(
    pool: &PgPool,
    tenant: &str,
    id: &str,
    after: &str,
    limit: i64,
) -> Result<Vec<String>> {
    sqlx::query_scalar(
        "SELECT filename FROM bulk_upload_files WHERE tenant_id=$1 AND bulk_id=$2
         AND bulk_id LIKE 'blkp-%' AND status IN ('pending','failed')
         AND filename COLLATE \"C\" > $3 ORDER BY filename COLLATE \"C\" LIMIT $4",
    )
    .bind(tenant)
    .bind(id)
    .bind(after)
    .bind(limit)
    .fetch_all(pool)
    .await
    .map_err(storage_err)
}

pub async fn counts(pool: &sqlx::PgPool, tenant: &str, id: &str) -> Result<(u64, u64, u64, u64)> {
    let (stored, skipped, pending, failed): (i32, i32, i32, i32) = sqlx::query_as(
        "SELECT stored,skipped_existing,received-stored-skipped_existing-failed,failed
        FROM bulk_manifests WHERE tenant_id=$1 AND bulk_id=$2",
    )
    .bind(tenant)
    .bind(id)
    .fetch_one(pool)
    .await
    .map_err(storage_err)?;
    Ok((stored as u64, skipped as u64, pending as u64, failed as u64))
}

#[derive(sqlx::FromRow)]
pub struct Status {
    pub label: Option<String>,
    pub status: String,
    pub total: i32,
    pub received: i32,
    pub next_part: i32,
    pub stored: i32,
    pub skipped_existing: i32,
    pub failed: i32,
    pub created_at: String,
    pub expires_at: String,
    pub completed_at: Option<String>,
}

pub async fn status(db: &mut PgConnection, tenant: &str, id: &str) -> Result<Status> {
    sqlx::query_as(
        "SELECT label,status,total,received,next_part,stored,skipped_existing,failed,
            created_at::text,expires_at::text,completed_at::text
         FROM bulk_manifests WHERE tenant_id=$1 AND bulk_id=$2 FOR SHARE",
    )
    .bind(tenant)
    .bind(id)
    .fetch_optional(db)
    .await
    .map_err(storage_err)?
    .ok_or_else(|| missing(id))
}

pub async fn part_sizes(
    db: &mut PgConnection,
    tenant: &str,
    id: &str,
    after: u32,
    limit: i64,
) -> Result<Vec<i32>> {
    sqlx::query_scalar(
        "SELECT entries FROM bulk_manifest_parts
            WHERE tenant_id=$1 AND bulk_id=$2 AND part>$3 ORDER BY part LIMIT $4",
    )
    .bind(tenant)
    .bind(id)
    .bind(after as i64)
    .bind(limit)
    .fetch_all(db)
    .await
    .map_err(storage_err)
}

pub async fn failures(
    db: &mut PgConnection,
    tenant: &str,
    id: &str,
    limit: i64,
) -> Result<Vec<(String, Option<String>)>> {
    sqlx::query_as(
        "SELECT filename,error FROM bulk_upload_files WHERE tenant_id=$1 AND bulk_id=$2
         AND status='failed' ORDER BY filename LIMIT $3",
    )
    .bind(tenant)
    .bind(id)
    .bind(limit)
    .fetch_all(db)
    .await
    .map_err(storage_err)
}

pub struct Completion {
    pub done: bool,
    pub total: i32,
    pub stored: i32,
    pub skipped: i32,
    pub missing: Vec<String>,
    pub missing_count: u64,
    pub mismatched: Vec<String>,
    pub mismatched_count: u64,
}

// Lock the same header as a chunk before reading source facts. One SQL
// snapshot covers every file. Only discrepancies cross the connection,
// in filename order, and only the first 100 of each kind are retained.
pub async fn complete(
    pool: &PgPool,
    tenant: &str,
    id: &str,
    sample_limit: usize,
) -> Result<Completion> {
    use tokio_stream::StreamExt;
    expire(pool, tenant, Some(id)).await?;
    let mut tx = pool.begin().await.map_err(storage_err)?;
    let h = locked(&mut tx, tenant, id).await?;
    if !matches!(h.status.as_str(), "open" | "completed") {
        return Err(invalid(format!(
            "bulk session {id} is {}. Seal its manifest before completion",
            h.status
        )));
    }
    let (stored, skipped): (i32, i32) = sqlx::query_as(
        "SELECT stored,skipped_existing FROM bulk_manifests WHERE tenant_id=$1 AND bulk_id=$2",
    )
    .bind(tenant)
    .bind(id)
    .fetch_one(&mut *tx)
    .await
    .map_err(storage_err)?;
    let mut missing = Vec::new();
    let mut mismatched = Vec::new();
    let mut missing_count = 0;
    let mut mismatched_count = 0;
    {
        let mut issues = sqlx::query_as::<_, (String, bool)>(
            "SELECT f.filename, f.status IN ('pending','failed') OR s.filename IS NULL
             FROM bulk_upload_files f LEFT JOIN sources s ON s.tenant_id=f.tenant_id AND s.filename=f.filename
             WHERE f.tenant_id=$1 AND f.bulk_id=$2
             AND (f.status IN ('pending','failed') OR s.content_hash IS DISTINCT FROM f.sha256
                  OR s.document_date IS DISTINCT FROM f.document_date)
             ORDER BY f.filename")
            .bind(tenant).bind(id).fetch(&mut *tx);
        while let Some(issue) = issues.next().await {
            let (filename, absent) = issue.map_err(storage_err)?;
            let sample = if absent {
                missing_count += 1;
                &mut missing
            } else {
                mismatched_count += 1;
                &mut mismatched
            };
            if sample.len() < sample_limit {
                sample.push(filename);
            }
        }
    }
    let done = missing_count == 0 && mismatched_count == 0 && stored + skipped == h.total;
    if done && h.status == "open" {
        sqlx::query(
            "UPDATE bulk_manifests SET status='completed',completed_at=clock_timestamp()
                     WHERE tenant_id=$1 AND bulk_id=$2",
        )
        .bind(tenant)
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(storage_err)?;
    }
    tx.commit().await.map_err(storage_err)?;
    Ok(Completion {
        done,
        total: h.total,
        stored,
        skipped,
        missing,
        missing_count,
        mismatched,
        mismatched_count,
    })
}

pub async fn mark(
    db: &mut PgConnection,
    tenant: &str,
    id: &str,
    name: &str,
    status: &str,
    error: Option<&str>,
    source_id: Option<&str>,
) -> Result<()> {
    sqlx::query(
        "WITH prior AS (
            SELECT status FROM bulk_upload_files WHERE tenant_id=$1 AND bulk_id=$2 AND filename=$3
        ), change AS (
            UPDATE bulk_upload_files f SET
                status=CASE WHEN f.status='stored' AND $4='skipped_existing' THEN 'stored' ELSE $4 END,
                error=$5, source_id=COALESCE($6,f.source_id),updated_at=now()
            FROM prior p WHERE tenant_id=$1 AND bulk_id=$2 AND filename=$3
            RETURNING p.status AS old_status,f.status AS new_status
        )
        UPDATE bulk_manifests SET
            stored=stored+(new_status='stored')::int-(old_status='stored')::int,
            failed=failed+(new_status='failed')::int-(old_status='failed')::int,
            skipped_existing=skipped_existing+(new_status='skipped_existing')::int-(old_status='skipped_existing')::int
        FROM change WHERE tenant_id=$1 AND bulk_id=$2 AND old_status<>new_status")
        .bind(tenant).bind(id).bind(name).bind(status).bind(error).bind(source_id)
        .execute(db).await.map_err(storage_err)?;
    Ok(())
}

/// A session of either protocol.
#[derive(sqlx::FromRow)]
pub struct Session {
    pub label: Option<String>,
    pub status: String,
    pub total: i64,
    pub created_at: String,
    pub expires_at: String,
    pub completed_at: Option<String>,
}

/// Ends the session first if its time is over.
pub async fn lookup(pool: &PgPool, tenant: &str, id: &str) -> Result<Option<Session>> {
    expire(pool, tenant, Some(id)).await?;
    sqlx::query_as(
        "SELECT label,status,total::bigint,created_at::text,expires_at::text,completed_at::text
        FROM bulk_manifests WHERE tenant_id=$1 AND bulk_id=$2",
    )
    .bind(tenant)
    .bind(id)
    .fetch_optional(pool)
    .await
    .map_err(storage_err)
}

/// Recent sessions across both upload protocols for the collections view.
#[derive(sqlx::FromRow)]
pub struct BulkUploadRow {
    pub bulk_id: String,
    pub label: Option<String>,
    pub status: String,
    pub total: i32,
    pub created_by: String,
    pub created_at: String,
    pub expires_at: String,
    pub completed_at: Option<String>,
    /// Files whose bytes this session stored.
    pub stored: i64,
    /// Files skipped because the corpus already held their bytes. Counted
    /// apart from `stored` (F15): both mean "the corpus holds it", but only
    /// `stored` means this upload wrote it.
    pub skipped: i64,
    pub failed: i64,
    pub pending: i64,
}

pub async fn recent(pool: &PgPool, tenant: &str, limit: i64) -> Result<Vec<BulkUploadRow>> {
    sqlx::query_as(
        "SELECT * FROM (
          SELECT b.bulk_id, b.label, b.status, b.total, b.created_by,
                b.created_at::text, b.expires_at::text, b.completed_at::text,
                count(f.filename) FILTER (WHERE f.status = 'stored') AS stored,
                count(f.filename) FILTER (WHERE f.status = 'skipped_existing') AS skipped,
                count(f.filename) FILTER (WHERE f.status = 'failed') AS failed,
                count(f.filename) FILTER (WHERE f.status = 'pending') AS pending
           FROM bulk_uploads b
           LEFT JOIN bulk_upload_files f
             ON f.tenant_id = b.tenant_id AND f.bulk_id = b.bulk_id
          WHERE b.tenant_id = $1
          GROUP BY b.tenant_id, b.bulk_id
          UNION ALL
          SELECT bulk_id,label,status,total,created_by,created_at::text,expires_at::text,completed_at::text,
                 stored::bigint,skipped_existing::bigint,failed::bigint,
                 (received-stored-skipped_existing-failed)::bigint
            FROM bulk_manifests WHERE tenant_id=$1
          ) AS sessions ORDER BY created_at::timestamptz DESC LIMIT $2",
    )
    .bind(tenant)
    .bind(limit)
    .fetch_all(pool)
    .await
    .map_err(storage_err)
}

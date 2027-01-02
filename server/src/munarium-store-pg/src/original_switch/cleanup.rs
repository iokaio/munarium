// SPDX-License-Identifier: Apache-2.0
use super::*;

// Keep the sweep at a fixed time so continuous expiry cannot hold up a move.
pub async fn due(
    c: &Catalog,
    at: &str,
    after: &(String, String),
) -> Result<Vec<(String, String, String, String)>> {
    sqlx::query_as("SELECT e.tenant_id,e.evidence_id,e.blob_path,regexp_replace(e.artifact_hash,'^sha256:','')
       FROM evidence_artifacts e WHERE (e.tenant_id,e.evidence_id)>($1,$2)
        AND e.state='committed' AND e.purged_at IS NULL AND NOT e.legal_hold AND e.expires_at<=$3::timestamptz
        AND NOT EXISTS(SELECT FROM original_move_locations l WHERE l.tenant_id=e.tenant_id
             AND l.kind='evidence' AND l.object_id=e.evidence_id AND l.retired_at IS NULL AND l.ordinary_cleanup_at IS NULL)
       ORDER BY e.tenant_id,e.evidence_id LIMIT 128")
        .bind(&after.0).bind(&after.1).bind(at).fetch_all(&c.pool).await.map_err(|_|DB)
}

pub async fn still_due(
    pool: &PgPool,
    t: &str,
    id: &str,
    hash: &str,
) -> munarium_core::Result<bool> {
    sqlx::query_scalar("SELECT EXISTS(SELECT FROM evidence_artifacts WHERE tenant_id=$1 AND evidence_id=$2
       AND regexp_replace(artifact_hash,'^sha256:','')=$3 AND state='committed' AND purged_at IS NULL
       AND NOT legal_hold AND expires_at<=clock_timestamp() AND NOT EXISTS(
          SELECT FROM original_move_locations WHERE tenant_id=$1 AND kind='evidence' AND object_id=$2 AND retired_at IS NULL AND ordinary_cleanup_at IS NULL))")
        .bind(t).bind(id).bind(hash).fetch_one(pool).await.map_err(crate::storage_err)
}

#[derive(sqlx::FromRow)]
pub struct Report {
    pub phase: String,
    pub denied: i64,
    pub denied_held: i64,
    pub expired_copied: i64,
    pub held: i64,
    pub requests: i64,
}

pub async fn report(pool: &PgPool) -> Result<Option<Report>> {
    sqlx::query_as("WITH m AS (SELECT s.move_id,s.phase FROM original_switches s
        ORDER BY closed_at DESC NULLS FIRST LIMIT 1)
       SELECT m.phase,
       (SELECT count(*) FROM source_retention WHERE denied AND cleanup_state<>'completed') denied,
       (SELECT count(*) FROM source_retention WHERE denied AND hold AND cleanup_state<>'completed') denied_held,
       (SELECT count(*) FROM evidence_artifacts e JOIN original_move_locations l
          ON l.tenant_id=e.tenant_id AND l.object_id=e.evidence_id AND l.kind='evidence'
          WHERE l.move_id=m.move_id AND l.location='target' AND l.verified_pass=m.move_id
            AND e.expires_at<=now() AND e.purged_at IS NULL) expired_copied,
       (SELECT count(*) FROM evidence_artifacts WHERE legal_hold AND purged_at IS NULL)
          +(SELECT count(*) FROM source_retention WHERE hold) held,
       (SELECT count(DISTINCT (tenant_id,kind,object_id)) FROM original_move_locations
           WHERE retired_at IS NULL AND ordinary_cleanup_at IS NULL AND purge_requested_at IS NOT NULL) requests FROM m")
        .fetch_optional(pool).await.map_err(|_|DB)
}

// An outstanding request on an unverified artifact cannot authorize a
// first copy. Preparation reports every affected ID. Keep the gate shut
// until the operator explicitly asks to admit ordinary DELETE again.
pub async fn interrupted(
    c: &Catalog,
    after: &(String, String),
) -> Result<Vec<(String, String, String, String, Option<Uuid>)>> {
    sqlx::query_as("SELECT e.tenant_id,e.evidence_id,e.blob_path,regexp_replace(e.artifact_hash,'^sha256:',''),req.move_id
       FROM evidence_artifacts e
       LEFT JOIN LATERAL (SELECT l.move_id FROM original_move_locations l
           WHERE l.tenant_id=e.tenant_id AND l.kind='evidence' AND l.object_id=e.evidence_id
             AND l.retired_at IS NULL AND l.ordinary_cleanup_at IS NULL AND l.purge_requested_at IS NOT NULL
           ORDER BY (l.move_id=$3) DESC,l.move_id LIMIT 1) req ON true
       WHERE (e.tenant_id,e.evidence_id)>($1,$2)
        AND NOT e.legal_hold AND e.purged_at IS NULL AND e.state<>'purged'
        AND (req.move_id IS NOT NULL OR EXISTS(SELECT FROM original_delete_retries d
           WHERE d.tenant_id=e.tenant_id AND d.evidence_id=e.evidence_id))
        AND NOT EXISTS(SELECT FROM original_move_locations l WHERE l.tenant_id=e.tenant_id AND l.kind='evidence'
              AND l.object_id=e.evidence_id AND l.move_id=$3 AND l.location='target' AND l.retired_at IS NULL AND l.ordinary_cleanup_at IS NULL AND l.verified_pass=$3)
       ORDER BY e.tenant_id,e.evidence_id LIMIT 128")
        .bind(&after.0).bind(&after.1).bind(c.id).fetch_all(&c.pool).await.map_err(|_|DB)
}

pub async fn reopen(c: &Catalog, source: &str) -> Result<()> {
    let mut tx = c.pool.begin().await.map_err(|_| DB)?;
    let (pause, tracking, _) = gate(&mut tx).await?;
    if pause != Some(c.id) || tracking != Some(c.id) {
        return Err(PAUSE);
    }
    owned(c, &mut tx).await?;
    fleet(&mut tx, source, true).await?;
    sqlx::query("UPDATE original_write_gate SET pause_id=NULL WHERE singleton")
        .execute(&mut *tx)
        .await
        .map_err(|_| DB)?;
    tx.commit().await.map_err(|_| DB)
}

pub async fn cancel_copy(
    c: &Catalog,
    key: &munarium_core::sources::SourceKey,
    id: &str,
    target: &dyn munarium_core::sources::SourceStore,
) -> Result<()> {
    let mut tx = c.pool.begin().await.map_err(|_| DB)?;
    owned(c, &mut tx).await?;
    let eligible=sqlx::query("SELECT FROM evidence_artifacts e WHERE tenant_id=$1 AND evidence_id=$2 AND blob_path=$3
        AND NOT legal_hold AND purged_at IS NULL AND EXISTS(
           SELECT FROM original_move_locations WHERE move_id=$4 AND location='target' AND kind='evidence'
             AND tenant_id=$1 AND object_id=$2 AND path=$3 AND verified_pass IS NULL AND retired_at IS NULL AND ordinary_cleanup_at IS NULL AND purge_requested_at IS NOT NULL)
        AND EXISTS(SELECT FROM original_write_gate WHERE pause_id=$4 AND tracking_id=$4) FOR UPDATE")
        .bind(&key.tenant).bind(id).bind(&key.path).bind(c.id).fetch_optional(&mut *tx).await.map_err(|_|DB)?;
    if eligible.is_none() {
        return Err("request belongs to another move or a hold changed");
    }
    // Only the new, exclusive destination may be cleared. A pre-existing
    // PostgreSQL row is never owned by an interrupted copy.
    let name = key.blob_name();
    if target.backend_id() == "pg" {
        sqlx::query("DELETE FROM source_blobs WHERE tenant_id=$1 AND blob_name=$2 AND EXISTS(
            SELECT FROM original_move_locations WHERE move_id=$3 AND location='target' AND tenant_id=$1
              AND kind='evidence' AND object_id=$4 AND created_pg)")
            .bind(&key.tenant).bind(&name).bind(c.id).bind(id).execute(&mut *tx).await.map_err(|_|DB)?;
        if sqlx::query("SELECT FROM source_blobs WHERE tenant_id=$1 AND blob_name=$2")
            .bind(&key.tenant)
            .bind(name)
            .fetch_optional(&mut *tx)
            .await
            .map_err(|_| DB)?
            .is_some()
        {
            return Err("existing PostgreSQL path must be retired separately");
        }
    } else {
        let clear = async {
            if target.exists(key).await? {
                target.delete(key).await?;
            }
            target.exists(key).await
        };
        if !matches!(
            tokio::time::timeout(std::time::Duration::from_secs(8), clear).await,
            Ok(Ok(false))
        ) {
            return Err("cannot confirm interrupted target is empty");
        }
    }
    // These two provisional records never certified a second location.
    // Keep the refused DELETE visible until ordinary cleanup succeeds.
    let count=sqlx::query("DELETE FROM original_move_locations WHERE move_id=$1 AND tenant_id=$2
        AND kind='evidence' AND object_id=$3 AND path=$4 AND verified_pass IS NULL AND retired_at IS NULL AND ordinary_cleanup_at IS NULL")
        .bind(c.id).bind(&key.tenant).bind(id).bind(&key.path)
        .execute(&mut *tx).await.map_err(|_|DB)?.rows_affected();
    if count != 2 {
        return Err("copy changed during cancellation");
    }
    tx.commit().await.map_err(|_| DB)
}

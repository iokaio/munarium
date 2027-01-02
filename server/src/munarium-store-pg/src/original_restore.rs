// SPDX-License-Identifier: Apache-2.0
//! Offline rebind. The pause survives a crash. Each retry supersedes
//! the previous attempt and rechecks the store before resuming any page.
use crate::{
    original_moves::{Catalog, Item},
    original_switch::{drained, gate},
};
use sqlx::PgConnection;
use uuid::Uuid;
type Result<T> = std::result::Result<T, &'static str>;
const DB: &str = "cannot check restoration, verify migrations 0171 and 0172";
const FENCE:&str="stop all Servers, use replicas confirm-stopped for unconfirmed instances, then check the move ID and drain the pause";
const LOST: &str = "another restore took over this pause";
const MERGE:&str="another store has outstanding objects here. Retire its copies first or restore into a fresh container";

async fn offline(tx: &mut PgConnection, c: &Catalog, new: &str) -> Result<String> {
    let (pause, tracking, active) = gate(tx).await?;
    if pause != Some(c.id) || tracking.is_some() {
        return Err(FENCE);
    }
    let old = active.ok_or("no recorded identity to restore")?;
    if old == new
        && !sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT FROM original_abandonments
          WHERE replacement_id=$1 AND destination=$2 AND completed_at IS NULL)",
        )
        .bind(c.id)
        .bind(new)
        .fetch_one(&mut *tx)
        .await
        .map_err(|_| DB)?
    {
        return Err("already the recorded store");
    }
    drained(tx).await?;
    let busy:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM server_replica_heartbeats
          WHERE expires_at>statement_timestamp()-make_interval(secs=>$1::double precision))
        OR EXISTS(SELECT FROM original_moves m LEFT JOIN original_switches s USING(move_id)
          WHERE s.closed_at IS NULL AND (m.move_id<>$2 OR m.restored_store IS DISTINCT FROM $3))
        OR EXISTS(SELECT FROM original_moves m WHERE m.move_id=$2 AND
          (m.restored_store IS DISTINCT FROM $3 OR m.source_identity<>$4
              OR EXISTS(SELECT FROM original_switches s WHERE s.move_id=$2 AND s.closed_at IS NOT NULL)))")
        .bind(crate::fleet::UNCONFIRMED_SECS as f64).bind(c.id).bind(new).bind(&old)
        .fetch_one(tx).await.map_err(|_|DB)?;
    if busy {
        return Err(FENCE);
    }
    Ok(old)
}

pub async fn start(c: &Catalog, new: &str, backend: &str) -> Result<String> {
    let mut tx = c.pool.begin().await.map_err(|_| DB)?;
    let old = offline(&mut tx, c, new).await?;
    if let Some(prior) = sqlx::query_scalar::<_, Uuid>(
        "SELECT interrupted_id FROM original_abandonments WHERE completed_at IS NULL",
    )
    .fetch_optional(&mut *tx)
    .await
    .map_err(|_| DB)?
    {
        eprintln!("repeat --abandon {prior} --move {}", c.id);
        return Err(FENCE);
    }
    let recorded = recorded_backend(&mut tx, &old).await?;
    if recorded.as_deref() != Some(backend) {
        return Err("restore requires the same backend as the recorded store");
    }
    sqlx::query("UPDATE original_write_gate SET restore_owner=$1 WHERE singleton")
        .bind(c.pass)
        .execute(&mut *tx)
        .await
        .map_err(|_| DB)?;
    tx.commit().await.map_err(|_| DB)?;
    Ok(old)
}

async fn owner(tx: &mut PgConnection, c: &Catalog) -> Result<()> {
    sqlx::query("SELECT FROM original_write_gate WHERE singleton AND pause_id=$1 AND restore_owner=$2 FOR SHARE")
        .bind(c.id).bind(c.pass).fetch_optional(tx).await.map_err(|_|DB)?.ok_or(LOST)?;
    Ok(())
}

// A comparison failure can give the old store back. Once metadata work
// starts only another successful comparison may release the fence.
pub async fn cancel(c: &Catalog) -> Result<()> {
    sqlx::query(
        "UPDATE original_write_gate SET restore_owner=NULL WHERE singleton
        AND pause_id=$1 AND restore_owner=$2
        AND NOT EXISTS(SELECT FROM original_abandonments WHERE replacement_id=$1)
        AND NOT EXISTS(SELECT FROM original_moves WHERE move_id=$1)",
    )
    .bind(c.id)
    .bind(c.pass)
    .execute(&c.pool)
    .await
    .map_err(|_| DB)?;
    Ok(())
}

pub async fn prepare(
    c: &Catalog,
    old: &str,
    new: &str,
    backend: &str,
    marker: Option<&str>,
) -> Result<()> {
    let mut tx = c.pool.begin().await.map_err(|_| DB)?;
    owner(&mut tx, c).await?;
    sqlx::query("INSERT INTO original_moves(move_id,source_identity,target_identity,initialized,restored_store,restored_marker)
        VALUES($1,$2,'restore:'||$1::uuid::text,true,$3,$4) ON CONFLICT (move_id) DO NOTHING")
        .bind(c.id).bind(old).bind(new).bind(marker).execute(&mut *tx).await.map_err(|_|DB)?;
    sqlx::query("INSERT INTO original_switches(move_id,source_backend,target_backend,phase,recovery_seconds)
          SELECT $1,$2,$2,'forward',max(recovery_seconds) FROM original_switches WHERE closed_at IS NOT NULL
          ON CONFLICT (move_id) DO NOTHING")
        .bind(c.id).bind(backend).execute(&mut *tx).await.map_err(|_|DB)?;
    tx.commit().await.map_err(|_| DB)
}

// The old store may itself be a previous restore. Never change its
// outstanding locations. Return to a former address only for the same
// logical objects, without combining two independent sets of bytes.
pub async fn compatible(c: &Catalog, old: &str, new: &str) -> Result<()> {
    let rows:Vec<(Uuid,String,String,String)>=sqlx::query_as("SELECT l.move_id,l.location,l.tenant_id,l.path
         FROM original_move_locations l JOIN original_moves m USING(move_id)
         WHERE l.retired_at IS NULL AND l.ordinary_cleanup_at IS NULL
          AND CASE WHEN l.location='source' THEN m.source_identity ELSE coalesce(m.restored_store,m.target_identity) END=$1
          AND NOT EXISTS(SELECT FROM original_move_locations p JOIN original_moves prev USING(move_id)
            WHERE p.tenant_id=l.tenant_id AND p.kind=l.kind AND p.object_id=l.object_id
              AND p.path=l.path AND p.retired_at IS NULL AND p.ordinary_cleanup_at IS NULL
              AND CASE WHEN p.location='source' THEN prev.source_identity
                  ELSE coalesce(prev.restored_store,prev.target_identity) END=$2)
          AND NOT EXISTS(SELECT FROM original_restore_records lost WHERE lost.tenant_id=l.tenant_id
             AND lost.kind=l.kind AND lost.object_id=l.object_id AND lost.reason='lost' AND lost.resolved_at IS NULL)
          LIMIT 16").bind(new).bind(old).fetch_all(&c.pool).await.map_err(|_|DB)?;
    if !rows.is_empty() {
        for (id, location, t, path) in rows {
            eprintln!("blocked by move {id} location {location} tenant {t:?} path {path:?}");
        }
        return Err(MERGE);
    }
    Ok(())
}

pub async fn extras(c: &Catalog, keys: Vec<String>) -> Result<Vec<String>> {
    sqlx::query_scalar("SELECT name FROM (SELECT name, split_part(name,'/',1) tenant,
          substr(name,strpos(name,'/')+1) path FROM unnest($1::text[]) k(name)) q
        WHERE strpos(name,'/')=0 OR NOT (
          EXISTS(SELECT FROM sources s LEFT JOIN source_retention r USING(tenant_id,source_id)
            WHERE s.tenant_id=q.tenant AND s.filename=q.path AND r.cleanup_state IS DISTINCT FROM 'completed')
          OR EXISTS(SELECT FROM evidence_artifacts e WHERE e.tenant_id=q.tenant AND e.evidence_id=substr(q.path,10) AND e.blob_path=q.path
            AND e.purged_at IS NULL AND e.state<>'purged'
            AND NOT EXISTS(SELECT FROM original_restore_records r WHERE r.tenant_id=e.tenant_id
                AND r.kind='evidence' AND r.object_id=e.evidence_id AND r.reason='erased' AND r.resolved_at IS NULL)))")
        .bind(keys).fetch_all(&c.pool).await.map_err(|_|DB)
}

pub async fn record_page(
    c: &Catalog,
    page: &[(&Item, String)],
    backend: &str,
    changed_store: bool,
) -> Result<()> {
    if page.is_empty() {
        return Ok(());
    }
    let mut tx = c.pool.begin().await.map_err(|_| DB)?;
    owner(&mut tx, c).await?;
    let tenants = page.iter().map(|(i, _)| &i.tenant).collect::<Vec<_>>();
    let ids = page.iter().map(|(i, _)| &i.id).collect::<Vec<_>>();
    let paths = page.iter().map(|(i, _)| &i.path).collect::<Vec<_>>();
    let hashes = page.iter().map(|(i, _)| &i.hash).collect::<Vec<_>>();
    let kind = &page[0].0.kind;
    // Rewriting addresses back to the same source creates no copies.
    if changed_store {
        sqlx::query(
            "INSERT INTO original_move_locations
        (move_id,tenant_id,kind,object_id,location,path,bytes_len,sha256,media_type,verified_pass)
        SELECT $1,q.tenant,$2,q.id,place,q.path,q.len,q.hash,q.media,$1
          FROM unnest($3::text[],$4::text[],$5::text[],$6::text[],$7::bigint[],$8::text[])
            q(tenant,id,path,hash,len,media)
          CROSS JOIN (VALUES ('source'),('target')) pair(place)
          ON CONFLICT (move_id,tenant_id,kind,object_id,location) DO NOTHING",
        )
        .bind(c.id)
        .bind(kind)
        .bind(&tenants)
        .bind(&ids)
        .bind(&paths)
        .bind(&hashes)
        .bind(page.iter().map(|(i, _)| i.len).collect::<Vec<_>>())
        .bind(page.iter().map(|(i, _)| &i.media).collect::<Vec<_>>())
        .execute(&mut *tx)
        .await
        .map_err(|_| DB)?;
    }
    sqlx::query("UPDATE original_restore_records r SET found_by=$4
        FROM unnest($1::text[],$2::text[]) q(tenant,id)
        WHERE r.tenant_id=q.tenant AND r.object_id=q.id AND r.kind=$3 AND r.reason='lost' AND r.resolved_at IS NULL")
       .bind(&tenants).bind(&ids).bind(kind).bind(c.pass).execute(&mut *tx).await.map_err(|_|DB)?;
    if kind == "source" {
        let n=sqlx::query("UPDATE sources s SET blob_uri=q.uri,storage_backend=$6
           FROM unnest($1::text[],$2::text[],$3::text[],$4::text[],$5::text[]) q(tenant,id,path,hash,uri)
           WHERE s.tenant_id=q.tenant AND s.source_id=q.id AND s.filename=q.path AND s.content_hash=q.hash
             AND q.uri<>'' AND NOT EXISTS(SELECT FROM source_retention r
                 WHERE r.tenant_id=q.tenant AND r.source_id=q.id AND r.denied)")
           .bind(&tenants).bind(&ids).bind(&paths).bind(&hashes)
           .bind(page.iter().map(|(_,u)|u).collect::<Vec<_>>()).bind(backend)
           .execute(&mut *tx).await.map_err(|_|DB)?.rows_affected();
        if n != page.iter().filter(|(i, _)| !i.denied).count() as u64 {
            return Err("source changed during restore");
        }
    }
    tx.commit().await.map_err(|_| DB)
}

pub async fn finish(
    c: &Catalog,
    old: &str,
    new: &str,
    actor: &str,
    records: &[Declaration],
) -> Result<()> {
    let mut tx = c.pool.begin().await.map_err(|_| DB)?;
    if offline(&mut tx, c, new).await? != old {
        return Err(LOST);
    }
    owner(&mut tx, c).await?;
    let n = sqlx::query(
        "UPDATE original_switches SET closed_at=clock_timestamp(),phase='active'
         WHERE move_id=$1 AND closed_at IS NULL AND phase='forward'",
    )
    .bind(c.id)
    .execute(&mut *tx)
    .await
    .map_err(|_| DB)?
    .rows_affected();
    if n != 1 {
        return Err(LOST);
    }
    sqlx::query(
        "UPDATE original_moves SET phase='verified',updated_at=clock_timestamp() WHERE move_id=$1",
    )
    .bind(c.id)
    .execute(&mut *tx)
    .await
    .map_err(|_| DB)?;
    sqlx::query(
        "UPDATE original_restore_records SET resolved_at=clock_timestamp()
        WHERE reason='lost' AND resolved_at IS NULL AND found_by=$1",
    )
    .bind(c.pass)
    .execute(&mut *tx)
    .await
    .map_err(|_| DB)?;
    for page in records.chunks(256) {
        sqlx::query("INSERT INTO original_restore_records(move_id,tenant_id,kind,object_id,reason,declared_by)
           SELECT $1,tenant,kind,id,reason,$2 FROM unnest($3::text[],$4::text[],$5::text[],$6::text[]) d(tenant,kind,id,reason)")
           .bind(c.id).bind(actor)
           .bind(page.iter().map(|d|&d.tenant).collect::<Vec<_>>())
           .bind(page.iter().map(|d|&d.kind).collect::<Vec<_>>())
           .bind(page.iter().map(|d|&d.id).collect::<Vec<_>>())
           .bind(page.iter().map(|d|&d.reason).collect::<Vec<_>>())
           .execute(&mut *tx).await.map_err(|_|"restore declarations refused. Check holds and repeat with the same destination")?;
    }
    sqlx::query(
        "UPDATE original_abandonments SET completed_at=clock_timestamp()
        WHERE replacement_id=$1 AND completed_at IS NULL",
    )
    .bind(c.id)
    .execute(&mut *tx)
    .await
    .map_err(|_| DB)?;
    sqlx::query(
        "UPDATE original_write_gate SET active_store=$1,restore_owner=NULL WHERE singleton",
    )
    .bind(new)
    .execute(&mut *tx)
    .await
    .map_err(|_| DB)?;
    tx.commit().await.map_err(|_| DB)?;
    crate::original_retirement::observe(&c.pool)
        .await
        .map_err(|_| {
            "restore complete, release time will be recorded by the next retirement command"
        })
}

pub struct Declaration {
    pub tenant: String,
    pub kind: String,
    pub id: String,
    pub reason: String,
}

pub async fn elsewhere(c: &Catalog, i: &Item, old: &str, new: &str) -> Result<bool> {
    sqlx::query_scalar("SELECT EXISTS(SELECT FROM original_move_locations l JOIN original_moves m USING(move_id)
          WHERE l.tenant_id=$1 AND l.kind=$2 AND l.object_id=$3 AND l.path=$4
            AND l.retired_at IS NULL AND l.ordinary_cleanup_at IS NULL
            AND CASE WHEN l.location='source' THEN m.source_identity ELSE coalesce(m.restored_store,m.target_identity) END NOT IN ($5,$6))")
        .bind(&i.tenant).bind(&i.kind).bind(&i.id).bind(&i.path).bind(old).bind(new).fetch_one(&c.pool).await.map_err(|_|DB)
}

pub async fn losses(pool: &sqlx::PgPool) -> Result<i64> {
    sqlx::query_scalar(
        "SELECT count(*) FROM original_restore_records WHERE reason='lost' AND resolved_at IS NULL",
    )
    .fetch_one(pool)
    .await
    .map_err(|_| DB)
}

pub async fn unavailable(
    pool: &sqlx::PgPool,
    tenant: &str,
    kind: &str,
    id: &str,
) -> munarium_core::Result<Option<String>> {
    let (offline, reason) = declaration(pool, tenant, kind, id).await?;
    if offline {
        return Err(munarium_core::KernelError::Storage(
            "original store restore in progress".into(),
        ));
    }
    Ok(reason)
}

// Maintenance reads the declarations behind its own fence. The Server
// must also enforce that fence when checking the same catalog records.
pub async fn prior(c: &Catalog, i: &Item) -> Result<Option<String>> {
    declaration(&c.pool, &i.tenant, &i.kind, &i.id)
        .await
        .map(|(_, reason)| reason)
        .map_err(|_| DB)
}

async fn declaration(
    pool: &sqlx::PgPool,
    tenant: &str,
    kind: &str,
    id: &str,
) -> munarium_core::Result<(bool, Option<String>)> {
    sqlx::query_as("SELECT restore_owner IS NOT NULL,(SELECT reason FROM original_restore_records
       WHERE tenant_id=$1 AND kind=$2 AND object_id=$3 AND resolved_at IS NULL AND reason IN ('lost','erased')
       ORDER BY declared_at DESC LIMIT 1) FROM original_write_gate WHERE singleton")
       .bind(tenant).bind(kind).bind(id).fetch_one(pool).await.map_err(crate::storage_err)
}

pub async fn invalid(c: &Catalog, page: &[Declaration]) -> Result<Vec<(String, String, String)>> {
    sqlx::query_as("SELECT d.tenant,d.kind,d.id
       FROM unnest($1::text[],$2::text[],$3::text[],$4::text[]) d(tenant,kind,id,reason)
       LEFT JOIN sources s ON d.kind='source' AND s.tenant_id=d.tenant AND s.source_id=d.id
       LEFT JOIN source_retention r ON r.tenant_id=s.tenant_id AND r.source_id=s.source_id
       LEFT JOIN evidence_artifacts e ON d.kind='evidence' AND e.tenant_id=d.tenant AND e.evidence_id=d.id
       WHERE (d.kind='source' AND (s.source_id IS NULL OR r.cleanup_state='completed'))
          OR (d.kind='evidence' AND (e.evidence_id IS NULL OR e.purged_at IS NOT NULL OR e.state='purged'))
          OR (d.reason='erased' AND (coalesce(r.hold,e.legal_hold,false) OR e.state='pending'))")
      .bind(page.iter().map(|d|&d.tenant).collect::<Vec<_>>())
      .bind(page.iter().map(|d|&d.kind).collect::<Vec<_>>())
      .bind(page.iter().map(|d|&d.id).collect::<Vec<_>>())
      .bind(page.iter().map(|d|&d.reason).collect::<Vec<_>>())
      .fetch_all(&c.pool).await.map_err(|_|DB)
}

async fn recorded_backend(tx: &mut PgConnection, old: &str) -> Result<Option<String>> {
    sqlx::query_scalar(
        "SELECT CASE WHEN s.phase='active'
        THEN s.target_backend ELSE s.source_backend END
        FROM original_switches s JOIN original_moves m USING(move_id)
        WHERE s.closed_at IS NOT NULL AND
          (CASE WHEN s.phase='active' THEN CASE WHEN s.target_backend='pg' THEN 'pg'
             ELSE coalesce(m.restored_store,m.target_identity) END ELSE m.source_identity END)=$1
        ORDER BY s.closed_at DESC LIMIT 1",
    )
    .bind(old)
    .fetch_optional(tx)
    .await
    .map_err(|_| DB)
}

// Serialize the handoff with fleet registration, switch leases and every
// restore page. A crash can leave either side of this transaction, never
// an unfenced catalog with half its addresses on the other store.
pub async fn abandon(
    c: &Catalog,
    interrupted: Uuid,
    new: &str,
    backend: &str,
) -> Result<Option<String>> {
    let mut tx = c.pool.begin().await.map_err(|_| DB)?;
    let (pause, tracking, active) = gate(&mut tx).await?;
    type Attempt = (Uuid, Uuid, String, bool, Option<Uuid>);
    let attempt: Option<Attempt> = sqlx::query_as(
        "SELECT interrupted_id,replacement_id,destination,completed_at IS NOT NULL,successor_id
         FROM original_abandonments WHERE completed_at IS NULL OR interrupted_id=$1
         ORDER BY completed_at NULLS FIRST LIMIT 1",
    )
    .bind(interrupted)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|_| DB)?;
    if let Some((_, _, _, _, Some(next))) = &attempt {
        eprintln!("recovery was replaced by {next}");
        return Err("use the successor recovery ID");
    }
    let replace = attempt
        .as_ref()
        .is_some_and(|(_, id, _, done, _)| !done && *id == interrupted);
    if let Some((prior, id, destination, done, _)) = attempt.filter(|_| !replace) {
        if prior != interrupted || id != c.id || destination != new {
            eprintln!("repeat --abandon {prior} --move {id} with store {destination}");
            return Err("use the recorded recovery IDs and destination");
        }
        if done {
            return Ok(None);
        }
        if pause != Some(c.id) || tracking.is_some() {
            return Err(FENCE);
        }
    } else {
        if replace {
            sqlx::query(
                "UPDATE original_abandonments SET completed_at=clock_timestamp(),successor_id=$2
                WHERE replacement_id=$1 AND completed_at IS NULL",
            )
            .bind(interrupted)
            .bind(c.id)
            .execute(&mut *tx)
            .await
            .map_err(|_| DB)?;
        }
        let phase: Option<String> =
            sqlx::query_scalar("SELECT phase FROM original_switches WHERE move_id=$1 FOR UPDATE")
                .bind(interrupted)
                .fetch_optional(&mut *tx)
                .await
                .map_err(|_| DB)?;
        match phase.as_deref() {
            Some("active") => return Err(
                "phase active cannot be abandoned. Start a new move or restore the present store",
            ),
            Some("copy" | "prepared" | "forward" | "rollback" | "cancelling") | None => (),
            _ => return Err("this move has already closed"),
        }
        if pause != Some(interrupted)
            || tracking.is_some_and(|t| t != interrupted)
            || c.id == interrupted
        {
            return Err(FENCE);
        }
        let eligible:bool=sqlx::query_scalar("SELECT
          (tracking_id IS NOT DISTINCT FROM $1 OR (tracking_id IS NULL AND restore_owner IS NOT NULL))
          AND NOT EXISTS(SELECT FROM original_moves WHERE move_id=$2)
          AND NOT EXISTS(SELECT FROM original_abandonments WHERE interrupted_id=$2 OR replacement_id=$2)
          FROM original_write_gate WHERE singleton")
          .bind(interrupted).bind(c.id).fetch_one(&mut *tx).await.map_err(|_|DB)?;
        if !eligible || (phase.is_none() && tracking.is_some()) {
            return Err(FENCE);
        }
        if phase.is_some() {
            let closed = sqlx::query("UPDATE original_switches s SET phase='aborted',owner_id=NULL,
                owner_until=NULL,closed_at=clock_timestamp() FROM original_moves m
                WHERE s.move_id=$1 AND m.move_id=s.move_id AND s.closed_at IS NULL
                AND (s.owner_until IS NULL OR s.owner_until<=clock_timestamp())
                AND m.source_identity=$2 AND s.source_backend=$3
                AND (CASE WHEN s.target_backend='pg' THEN 'pg' ELSE coalesce(m.restored_store,m.target_identity) END)<>$4")
                .bind(interrupted).bind(&active).bind(backend).bind(new)
                .execute(&mut *tx).await.map_err(|_|DB)?.rows_affected();
            if closed != 1 {
                return Err("wait for the move lease to expire and configure the source backend away from the abandoned target");
            }
        } else if recorded_backend(&mut tx, active.as_deref().ok_or(FENCE)?)
            .await?
            .as_deref()
            != Some(backend)
        {
            return Err("use the recorded source backend");
        }
        sqlx::query("INSERT INTO original_abandonments(interrupted_id,replacement_id,destination) VALUES($1,$2,$3)")
            .bind(interrupted).bind(c.id).bind(new).execute(&mut *tx).await.map_err(|_|DB)?;
    }
    sqlx::query("UPDATE original_write_gate SET pause_id=$1,tracking_id=NULL,restore_owner=$2 WHERE singleton")
        .bind(c.id).bind(c.pass).execute(&mut *tx).await.map_err(|_|DB)?;
    let old = offline(&mut tx, c, new).await?;
    tx.commit().await.map_err(|_| DB)?;
    Ok(Some(old))
}

pub async fn abandoned_targets(pool: &sqlx::PgPool) -> Result<Vec<(Uuid, Uuid, String, i64)>> {
    sqlx::query_as("SELECT a.interrupted_id,a.replacement_id,
        CASE WHEN s.target_backend='pg' THEN 'pg' ELSE coalesce(m.restored_store,m.target_identity) END,
        (SELECT count(*) FROM original_move_locations l WHERE l.move_id=a.interrupted_id
           AND l.location='target' AND l.retired_at IS NULL AND l.ordinary_cleanup_at IS NULL)
        FROM original_abandonments a JOIN original_moves m ON a.interrupted_id=m.move_id
        JOIN original_switches s ON s.move_id=m.move_id ORDER BY a.started_at")
        .fetch_all(pool).await.map_err(|_|DB)
}

pub async fn pg_keys(
    pool: &sqlx::PgPool,
    after: &(String, String),
) -> Result<Vec<(String, String)>> {
    sqlx::query_as(
        "SELECT tenant_id,blob_name FROM source_blobs
       WHERE (tenant_id,blob_name)>($1,$2) ORDER BY tenant_id,blob_name LIMIT 256",
    )
    .bind(&after.0)
    .bind(&after.1)
    .fetch_all(pool)
    .await
    .map_err(|_| DB)
}

pub async fn authorized_delete(c: &Catalog, i: &Item) -> Result<bool> {
    sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM original_delete_retries
        WHERE tenant_id=$1 AND evidence_id=$2)",
    )
    .bind(&i.tenant)
    .bind(&i.id)
    .fetch_one(&c.pool)
    .await
    .map_err(|_| DB)
}

// A catalog backup may fall between a successful PUT and its catalog
// commit. A path absent from the live listing is not enough to establish
// that the bytes have no owner. Include historical and retained records.
pub async fn referenced(
    c: &Catalog,
    keys: &[munarium_core::sources::SourceKey],
) -> Result<Vec<(String, bool, bool)>> {
    // Return one row per match. A path match or any protected revision
    // takes precedence over a readable original with identical bytes.
    sqlx::query_as("WITH candidates AS (
       SELECT name,tenant,path,sid,digest,CASE WHEN path LIKE 'evidence/%' THEN substr(path,10) END eid
         FROM unnest($1::text[],$2::text[],$3::text[],$4::text[],$5::text[]) q(name,tenant,path,sid,digest)),
       hits AS (
         SELECT q.name,q.tenant,'source' kind,s.source_id id,s.source_id=q.sid OR s.filename=q.path blocked,true current_bytes
           FROM candidates q JOIN sources s ON s.tenant_id=q.tenant AND
             (s.source_id=q.sid OR s.filename=q.path OR s.content_hash=q.digest)
         UNION ALL
         SELECT q.name,q.tenant,'evidence',e.evidence_id,
             e.evidence_id IS NOT DISTINCT FROM q.eid OR e.blob_path=q.path
             OR e.legal_hold OR e.purged_at IS NOT NULL OR e.state<>'committed',true
           FROM candidates q JOIN evidence_artifacts e ON e.tenant_id=q.tenant
             AND (e.evidence_id=q.eid OR e.blob_path=q.path OR e.artifact_hash IN (q.digest,'sha256:'||q.digest))
         UNION ALL
         SELECT q.name,q.tenant,l.kind,l.object_id,l.path=q.path OR l.purge_requested_at IS NOT NULL,false
           FROM candidates q JOIN original_move_locations l ON l.tenant_id=q.tenant
             AND (l.path=q.path OR l.sha256=q.digest)
         UNION ALL
         SELECT q.name,q.tenant,'source',r.source_id,true,false FROM candidates q
           JOIN source_retention r ON r.tenant_id=q.tenant AND (r.source_id=q.sid OR r.path=q.path)
         UNION ALL
         SELECT q.name,q.tenant,d.kind,d.object_id,true,false FROM candidates q
           JOIN original_restore_records d ON d.tenant_id=q.tenant AND
             ((d.kind='source' AND d.object_id=q.sid) OR (d.kind='evidence' AND d.object_id=q.eid))
         UNION ALL
         SELECT q.name,q.tenant,'evidence',r.evidence_id,true,false FROM candidates q
           JOIN original_delete_retries r ON r.tenant_id=q.tenant AND r.evidence_id=q.eid
       )
       SELECT h.name,bool_or(coalesce(h.blocked,true)
          OR (h.kind='source' AND EXISTS(SELECT FROM source_retention r WHERE r.tenant_id=h.tenant
             AND r.source_id=h.id AND (r.denied OR r.hold OR r.cleanup_state='completed')))
          OR (h.kind='evidence' AND EXISTS(SELECT FROM evidence_artifacts e WHERE e.tenant_id=h.tenant
             AND e.evidence_id=h.id AND (e.legal_hold OR e.purged_at IS NOT NULL OR e.state='purged')))
          OR EXISTS(SELECT FROM original_restore_records d WHERE d.tenant_id=h.tenant
             AND d.kind=h.kind AND d.object_id=h.id AND d.resolved_at IS NULL AND d.reason IN ('lost','erased'))
          OR (h.kind='evidence' AND EXISTS(SELECT FROM original_delete_retries r WHERE r.tenant_id=h.tenant
             AND r.evidence_id=h.id))),bool_or(h.current_bytes)
       FROM hits h GROUP BY h.name")
        .bind(keys.iter().map(|k|k.blob_name()).collect::<Vec<_>>())
        .bind(keys.iter().map(|k|&k.tenant).collect::<Vec<_>>())
        .bind(keys.iter().map(|k|&k.path).collect::<Vec<_>>())
        .bind(keys.iter().map(|k|k.source_id()).collect::<Vec<_>>())
        .bind(keys.iter().map(|k|(!k.content_hash.is_empty()).then_some(k.content_hash.as_str())).collect::<Vec<_>>())
        .fetch_all(&c.pool).await.map_err(|_|DB)
}

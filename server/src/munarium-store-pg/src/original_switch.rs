// SPDX-License-Identifier: Apache-2.0
//! A catalog has one active original store. A verified pair can serve
//! during a rolling restart only while the write gate is drained.
pub mod cleanup;
use crate::original_moves::{Catalog, Item};
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;
type Result<T> = std::result::Result<T, &'static str>;
const DB: &str = "original switch unavailable, check the catalog and migration 0166";
const FLEET: &str =
    "upgrade or fence all older Servers, confirm stopped instances and check store settings";
const PAUSE: &str = "pause this move and drain every original writer first";
const LOST: &str = "copy lease expired or another command is active";

pub struct Stores<'a> {
    pub from: &'a str,
    pub to: &'a str,
    pub source: &'a str,
    pub target: &'a str,
    pub recovery: i64,
}

impl Stores<'_> {
    // 0155 reserves each destination once. Reserve a distinct assignment
    // for each return to the same PG table. Its physical identity remains
    // pg, so every return must pass the full conflict check.
    pub fn assignment(&self, id: Uuid) -> String {
        if self.target == "pg" {
            format!("pg:{id}")
        } else {
            self.to.into()
        }
    }
}

pub(crate) async fn gate(
    db: &mut PgConnection,
) -> Result<(Option<Uuid>, Option<Uuid>, Option<String>)> {
    sqlx::query("LOCK TABLE original_write_gate IN EXCLUSIVE MODE")
        .execute(&mut *db)
        .await
        .map_err(|_| DB)?;
    sqlx::query_as("SELECT pause_id,tracking_id,active_store FROM original_write_gate WHERE singleton FOR UPDATE")
        .fetch_one(db).await.map_err(|_|DB)
}

// The gate lock keeps registrations behind the decision. Expired rows that
// have not yet been confirmed stopped remain a barrier to switching.
async fn fleet(db: &mut PgConnection, store: &str, require_live: bool) -> Result<()> {
    check_fleet(db, store, require_live, true).await
}

pub(crate) async fn check_fleet(
    db: &mut PgConnection,
    store: &str,
    require_live: bool,
    switching: bool,
) -> Result<()> {
    let (wrong, live, cloud): (bool, bool, bool) = sqlx::query_as(
        "SELECT coalesce(bool_or(NOT ('original-tracking-v1'=ANY(capabilities)
          AND 'original-switch-v1'=ANY(capabilities) AND $1=ANY(capabilities))),false),
          coalesce(bool_or(expires_at>clock_timestamp()),false),
          coalesce(bool_or('original-cloud-index'=ANY(capabilities)),false)
         FROM server_replica_heartbeats
         WHERE expires_at>statement_timestamp()-make_interval(secs=>$2::double precision)",
    )
    .bind(format!("original-store-{store}"))
    .bind(crate::fleet::UNCONFIRMED_SECS as f64)
    .fetch_one(db)
    .await
    .map_err(|_| DB)?;
    if switching && cloud {
        return Err("cloud index shares original store settings. Keep its account and endpoint unchanged and move the index to independent storage first");
    }
    if wrong || require_live && !live {
        return Err(FLEET);
    }
    Ok(())
}

pub(crate) async fn drained(db: &mut PgConnection) -> Result<()> {
    let busy: bool = sqlx::query_scalar("SELECT EXISTS(SELECT FROM original_writers)")
        .fetch_one(db)
        .await
        .map_err(|_| DB)?;
    if busy {
        return Err(PAUSE);
    }
    Ok(())
}

pub async fn claim(c: &Catalog, stores: &Stores<'_>, command: &str) -> Result<String> {
    let mut tx = c.pool.begin().await.map_err(|_| DB)?;
    let (pause, tracking, active) = gate(&mut tx).await?;
    if tracking.is_some_and(|id| id != c.id)
        || pause.is_some_and(|id| id != c.id)
        || active.as_deref().is_some_and(|s| s != stores.from)
        || stores.from == stores.to
    {
        return Err("wrong active store or move ID");
    }
    if tracking.is_none() {
        if command != "copy" || pause.is_some() {
            return Err("start with live copy while writes are open");
        }
        fleet(&mut tx, stores.from, true).await?;
        sqlx::query(
            "INSERT INTO original_moves(move_id,source_identity,target_identity) VALUES($1,$2,$3)",
        )
        .bind(c.id)
        .bind(stores.from)
        .bind(stores.assignment(c.id))
        .execute(&mut *tx)
        .await
        .map_err(|_| "use a new move ID and unassigned destination")?;
        sqlx::query("INSERT INTO original_switches(move_id,source_backend,target_backend,phase,recovery_seconds)
            VALUES($1,$2,$3,'copy',$4)").bind(c.id).bind(stores.source).bind(stores.target).bind(stores.recovery)
            .execute(&mut *tx).await.map_err(|_|DB)?;
        sqlx::query(
            "UPDATE original_write_gate SET tracking_id=$1,active_store=$2 WHERE singleton",
        )
        .bind(c.id)
        .bind(stores.from)
        .execute(&mut *tx)
        .await
        .map_err(|_| DB)?;
    }
    let phase:String=sqlx::query_scalar("UPDATE original_switches s SET owner_id=$2,owner_until=clock_timestamp()+interval '60 seconds'
        FROM original_moves m WHERE s.move_id=$1 AND m.move_id=s.move_id AND m.source_identity=$3 AND m.target_identity=$4
          AND s.recovery_seconds=$5 AND (s.owner_id IS NULL OR s.owner_until<=clock_timestamp()) RETURNING s.phase")
        .bind(c.id).bind(c.pass).bind(stores.from).bind(stores.assignment(c.id)).bind(stores.recovery)
        .fetch_optional(&mut *tx).await.map_err(|_|DB)?.ok_or("check the lease, recovery interval and store pair")?;
    match (command, phase.as_str()) {
        ("copy", "copy") => fleet(&mut tx, stores.from, false).await?,
        ("prepare" | "reopen", "copy")
        | ("finish", "prepared" | "forward")
        | ("rollback", "copy" | "prepared" | "forward" | "rollback" | "cancelling") => {
            if pause != Some(c.id) {
                return Err(PAUSE);
            }
            drained(&mut tx).await?;
            if command == "prepare" {
                fleet(&mut tx, stores.from, false).await?;
            }
        }
        _ => return Err("command unavailable in this move phase"),
    }
    tx.commit().await.map_err(|_| DB)?;
    Ok(phase)
}

pub async fn renew(c: &Catalog) -> Result<()> {
    let n = sqlx::query(
        "UPDATE original_switches SET owner_until=clock_timestamp()+interval '60 seconds'
        WHERE move_id=$1 AND owner_id=$2 AND owner_until>clock_timestamp()",
    )
    .bind(c.id)
    .bind(c.pass)
    .execute(&c.pool)
    .await
    .map_err(|_| DB)?
    .rows_affected();
    if n != 1 {
        return Err(LOST);
    }
    Ok(())
}

pub async fn release(c: &Catalog) -> Result<()> {
    sqlx::query("UPDATE original_switches SET owner_id=NULL,owner_until=NULL WHERE move_id=$1 AND owner_id=$2")
        .bind(c.id).bind(c.pass).execute(&c.pool).await.map_err(|_|DB)?;
    Ok(())
}

pub async fn ready(c: &Catalog) -> Result<()> {
    let earlier: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM original_writers WHERE tracking_id IS DISTINCT FROM $1)",
    )
    .bind(c.id)
    .fetch_one(&c.pool)
    .await
    .map_err(|_| DB)?;
    if earlier {
        return Err("tracking enabled, wait for earlier leases to drain and repeat copy");
    }
    Ok(())
}

// Do not reuse a receipt from an older digest, a pending upload, or
// another destination. The caller only asks for one keyset page at a time.
pub async fn reusable(
    c: &Catalog,
    items: &[Item],
) -> Result<std::collections::HashSet<(String, String)>> {
    let rows:Vec<(String,String)>=sqlx::query_as(
        "SELECT q.tenant_id,q.object_id FROM unnest($2::text[],$3::text[],$4::text[],$5::text[],$6::bigint[],$7::text[])
           q(tenant_id,object_id,path,sha,len,media)
         JOIN original_move_locations l ON l.tenant_id=q.tenant_id AND l.object_id=q.object_id
            AND l.path=q.path AND l.sha256=q.sha AND l.bytes_len=q.len AND l.media_type=q.media
         WHERE l.move_id=$1 AND l.kind=$8 AND l.retired_at IS NULL AND l.ordinary_cleanup_at IS NULL
           AND l.verified_pass=$1
         GROUP BY q.tenant_id,q.object_id HAVING count(*)=2")
        .bind(c.id).bind(items.iter().map(|i|&i.tenant).collect::<Vec<_>>())
        .bind(items.iter().map(|i|&i.id).collect::<Vec<_>>())
        .bind(items.iter().map(|i|&i.path).collect::<Vec<_>>())
        .bind(items.iter().map(|i|&i.hash).collect::<Vec<_>>())
        .bind(items.iter().map(|i|i.len).collect::<Vec<_>>())
        .bind(items.iter().map(|i|&i.media).collect::<Vec<_>>())
        .bind(&items[0].kind).fetch_all(&c.pool).await.map_err(|_|DB)?;
    Ok(rows.into_iter().collect())
}

async fn owned(c: &Catalog, db: &mut PgConnection) -> Result<()> {
    let held=sqlx::query("SELECT FROM original_switches WHERE move_id=$1 AND owner_id=$2 AND owner_until>clock_timestamp() FOR SHARE")
        .bind(c.id).bind(c.pass).fetch_optional(db).await.map_err(|_|DB)?;
    if held.is_none() {
        return Err(LOST);
    }
    Ok(())
}

async fn current(tx: &mut PgConnection, i: &Item) -> Result<()> {
    let ok: bool = if i.kind == "source" {
        sqlx::query_scalar("SELECT EXISTS(SELECT FROM sources s LEFT JOIN source_retention r USING(tenant_id,source_id)
            WHERE s.tenant_id=$1 AND s.source_id=$2 AND s.filename=$3 AND s.content_hash=$4
              AND s.bytes_len=$5 AND s.media_type=$6 AND NOT coalesce(r.denied,false))")
            .bind(&i.tenant).bind(&i.id).bind(&i.path).bind(&i.hash).bind(i.len).bind(&i.media)
            .fetch_one(tx).await.map_err(|_|DB)?
    } else {
        sqlx::query_scalar("SELECT EXISTS(SELECT FROM evidence_artifacts
            WHERE tenant_id=$1 AND evidence_id=$2 AND blob_path=$3 AND regexp_replace(artifact_hash,'^sha256:','')=$4
             AND bytes_len=$5 AND media_type=$6 AND state<>'purged' AND purged_at IS NULL
            )")
            .bind(&i.tenant).bind(&i.id).bind(&i.path).bind(&i.hash).bind(i.len).bind(&i.media)
            .fetch_one(tx).await.map_err(|_|DB)?
    };
    if !ok {
        return Err("revision or retention changed");
    }
    Ok(())
}

pub async fn begin_item(c: &Catalog, i: &Item) -> Result<()> {
    let mut tx = c.pool.begin().await.map_err(|_| DB)?;
    owned(c, &mut tx).await?;
    // A purge may not select the item between the current check and
    // recording both locations. Source denials use the same path lock.
    if i.kind == "source" {
        crate::source_retention::lock_source(&mut tx, &i.tenant, &i.path)
            .await
            .map_err(|_| DB)?;
    } else {
        sqlx::query(
            "SELECT FROM evidence_artifacts WHERE tenant_id=$1 AND evidence_id=$2 FOR UPDATE",
        )
        .bind(&i.tenant)
        .bind(&i.id)
        .fetch_one(&mut *tx)
        .await
        .map_err(|_| DB)?;
    }
    if i.kind == "evidence" {
        let pending: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM evidence_artifacts e
          WHERE e.tenant_id=$1 AND e.evidence_id=$2 AND NOT e.legal_hold AND e.purged_at IS NULL AND (
            EXISTS(SELECT FROM original_delete_retries WHERE tenant_id=$1 AND evidence_id=$2)
            OR EXISTS(SELECT FROM original_move_locations l WHERE l.tenant_id=$1 AND l.object_id=$2
              AND l.kind='evidence' AND l.retired_at IS NULL AND l.ordinary_cleanup_at IS NULL AND l.purge_requested_at IS NOT NULL)))",
        )
        .bind(&i.tenant)
        .bind(&i.id)
        .fetch_one(&mut *tx)
        .await
        .map_err(|_| DB)?;
        if pending {
            return Err("purge requested before first copy, pause and prepare");
        }
    }
    let writing: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM original_writer_paths
        WHERE move_id=$1 AND tenant_id=$2 AND path=$3)",
    )
    .bind(c.id)
    .bind(&i.tenant)
    .bind(&i.path)
    .fetch_one(&mut *tx)
    .await
    .map_err(|_| DB)?;
    if writing {
        return Err("writer still owns path");
    }
    current(&mut tx, i).await?;
    c.intent_in(&mut tx, i).await?;
    tx.commit().await.map_err(|_| DB)
}

pub async fn publish(c: &Catalog, i: &Item) -> Result<()> {
    let mut tx = c.pool.begin().await.map_err(|_| DB)?;
    owned(c, &mut tx).await?;
    let n = sqlx::query(
        "UPDATE original_move_locations SET verified_pass=$1,attempt_id=NULL
        WHERE move_id=$1 AND tenant_id=$2 AND kind=$3 AND object_id=$4
          AND attempt_id=$5 AND retired_at IS NULL AND ordinary_cleanup_at IS NULL",
    )
    .bind(c.id)
    .bind(&i.tenant)
    .bind(&i.kind)
    .bind(&i.id)
    .bind(c.pass)
    .execute(&mut *tx)
    .await
    .map_err(|_| DB)?
    .rows_affected();
    if n != 2 {
        return Err("copy invalidated");
    }
    // Separate snapshot after taking both row locks. A concurrent writer
    // starting later must wait for us and will invalidate our receipt.
    let busy:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM original_writer_paths WHERE move_id=$1 AND tenant_id=$2 AND path=$3)")
        .bind(c.id).bind(&i.tenant).bind(&i.path).fetch_one(&mut *tx).await.map_err(|_|DB)?;
    if busy {
        return Err("writer still owns path");
    }
    current(&mut tx, i).await?;
    tx.commit().await.map_err(|_| DB)
}

pub async fn put_pg(c: &Catalog, i: &Item, bytes: &[u8]) -> Result<()> {
    let mut tx = c.pool.begin().await.map_err(|_| DB)?;
    owned(c, &mut tx).await?;
    sqlx::query(
        "WITH created AS (INSERT INTO source_blobs(tenant_id,blob_name,bytes) VALUES($1,$2,$3)
         ON CONFLICT (tenant_id,blob_name) DO UPDATE SET bytes=EXCLUDED.bytes
          WHERE EXISTS(SELECT FROM original_move_locations l WHERE l.move_id=$4
            AND l.location='target' AND l.tenant_id=$1 AND l.kind=$5 AND l.object_id=$6
            AND l.path=$7 AND l.created_pg AND l.retired_at IS NULL AND l.attempt_id=$8)
          RETURNING tenant_id)
         UPDATE original_move_locations SET created_pg=true WHERE tenant_id=$1 AND move_id=$4
           AND kind=$5 AND object_id=$6 AND location='target' AND EXISTS(SELECT FROM created)",
    )
    .bind(&i.tenant)
    .bind(format!("{}/{}", i.tenant, i.path))
    .bind(bytes)
    .bind(c.id)
    .bind(&i.kind)
    .bind(&i.id)
    .bind(&i.path)
    .bind(c.pass)
    .execute(&mut *tx)
    .await
    .map_err(|_| DB)?;
    tx.commit().await.map_err(|_| DB)
}

// Check every existing PostgreSQL path before attempting even one PUT.
// A missing destination row is fine. An unexplained one is a conflict.
pub async fn pg_conflicts(c: &Catalog, before_copy: bool) -> Result<i64> {
    let mut after = (String::new(), String::new());
    let mut conflicts = 0;
    loop {
        let page:Vec<(String,String,bool)>=sqlx::query_as(
            "WITH b AS MATERIALIZED (
              SELECT tenant_id,blob_name,substr(blob_name,length(tenant_id)+2) AS path,
              octet_length(bytes) AS len,encode(sha256(bytes),'hex') AS hash
              FROM source_blobs WHERE (tenant_id,blob_name)>($1,$2)
              ORDER BY tenant_id,blob_name LIMIT 128)
             SELECT b.tenant_id,b.blob_name, b.blob_name=b.tenant_id||'/'||b.path AND
              (EXISTS(SELECT FROM original_move_locations l
                WHERE l.move_id=$3 AND l.tenant_id=b.tenant_id AND l.path=b.path AND l.location='target'
                  AND l.retired_at IS NULL AND l.created_pg AND ($4 OR (l.kind='source' AND EXISTS(
                      SELECT FROM source_retention r WHERE r.tenant_id=l.tenant_id AND r.source_id=l.object_id AND r.denied))))
               OR EXISTS(SELECT FROM sources s WHERE s.tenant_id=b.tenant_id AND s.filename=b.path
                 AND s.content_hash=b.hash AND s.bytes_len=b.len)
               OR EXISTS(SELECT FROM evidence_artifacts e WHERE e.tenant_id=b.tenant_id AND e.blob_path=b.path
                 AND regexp_replace(e.artifact_hash,'^sha256:','')=b.hash AND e.bytes_len=b.len AND e.purged_at IS NULL))
             FROM b ORDER BY b.tenant_id,b.blob_name")
            .bind(&after.0).bind(&after.1).bind(c.id).bind(before_copy).fetch_all(&c.pool).await.map_err(|_|DB)?;
        if page.is_empty() {
            if !before_copy && sqlx::query("SELECT FROM original_move_locations l
                WHERE l.move_id=$1 AND l.location='target' AND l.verified_pass=$1 AND l.retired_at IS NULL
                AND NOT EXISTS(SELECT FROM source_blobs b WHERE b.tenant_id=l.tenant_id
                   AND b.blob_name=l.tenant_id||'/'||l.path) LIMIT 1")
                .bind(c.id).fetch_optional(&c.pool).await.map_err(|_|DB)?.is_some(){
                return Err("verified PostgreSQL destination row missing, run live rollback before starting a new move")
            }
            return Ok(conflicts);
        }
        for (t, k, ok) in page {
            after = (t, k);
            conflicts += i64::from(!ok);
        }
    }
}

pub async fn stage(c: &Catalog, store: &str, phase: &str) -> Result<()> {
    let mut tx = c.pool.begin().await.map_err(|_| DB)?;
    let (pause, tracking, _) = gate(&mut tx).await?;
    if pause != Some(c.id) || tracking != Some(c.id) {
        return Err(PAUSE);
    }
    drained(&mut tx).await?;
    fleet(&mut tx, store, phase != "prepared").await?;
    owned(c, &mut tx).await?;
    sqlx::query("UPDATE original_switches SET phase=$2 WHERE move_id=$1")
        .bind(c.id)
        .bind(phase)
        .execute(&mut *tx)
        .await
        .map_err(|_| DB)?;
    tx.commit().await.map_err(|_| DB)
}

pub async fn resume(c: &Catalog, store: &str, rollback: bool) -> Result<()> {
    let mut tx = c.pool.begin().await.map_err(|_| DB)?;
    let (pause, tracking, _) = gate(&mut tx).await?;
    if pause != Some(c.id) || tracking != Some(c.id) {
        return Err(PAUSE);
    }
    drained(&mut tx).await?;
    fleet(&mut tx, store, true).await?;
    owned(c, &mut tx).await?;
    let n = sqlx::query(
        "UPDATE original_switches SET phase=$2,closed_at=clock_timestamp()
        WHERE move_id=$1 AND (phase=$3 OR (phase='cancelling' AND $3='rollback'))",
    )
    .bind(c.id)
    .bind(if rollback { "aborted" } else { "active" })
    .bind(if rollback { "rollback" } else { "forward" })
    .execute(&mut *tx)
    .await
    .map_err(|_| DB)?
    .rows_affected();
    if n != 1 {
        return Err("finish reconciliation first");
    }
    sqlx::query("UPDATE original_write_gate SET active_store=$1,pause_id=NULL,tracking_id=NULL WHERE singleton")
        .bind(store).execute(&mut *tx).await.map_err(|_|DB)?;
    tx.commit().await.map_err(|_| DB)?;
    crate::original_retirement::observe(&c.pool)
        .await
        .map_err(|_| "switch closed, release time will be observed by the next retirement command")
}

pub async fn paired(
    pool: &PgPool,
    tenant: &str,
    id: &str,
    hash: &str,
    store: &str,
) -> Result<bool> {
    sqlx::query_scalar("SELECT EXISTS(SELECT FROM original_write_gate g
          JOIN original_switches s ON s.move_id=g.tracking_id
          JOIN original_moves m ON m.move_id=s.move_id
          JOIN original_move_locations l ON l.move_id=m.move_id
          JOIN sources o ON o.tenant_id=l.tenant_id AND o.source_id=l.object_id
          WHERE g.pause_id=m.move_id AND s.phase IN ('prepared','forward','rollback')
            AND l.tenant_id=$1 AND l.kind='source' AND l.object_id=$2 AND l.sha256=$3
            AND l.path=o.filename AND l.bytes_len=o.bytes_len AND l.sha256=o.content_hash
            AND l.verified_pass=m.move_id AND l.retired_at IS NULL AND l.ordinary_cleanup_at IS NULL
            AND ((l.location='target' AND (CASE WHEN s.target_backend='pg' THEN 'pg' ELSE m.target_identity END)=$4) OR (l.location='source' AND m.source_identity=$4)))")
        .bind(tenant).bind(id).bind(hash).bind(store).fetch_one(pool).await.map_err(|_|DB)
}

/// One short transaction per keyset page. Migration 0040 serializes
/// each UPDATE with a denial. A denial racing this page can require a retry.
pub async fn reconcile(c: &Catalog, page: &[(&Item, String)], backend: &str) -> Result<()> {
    if page.is_empty() {
        return Ok(());
    }
    let mut tx = c.pool.begin().await.map_err(|_| DB)?;
    owned(c, &mut tx).await?;
    let n=sqlx::query("UPDATE sources s SET storage_backend=$2,blob_uri=q.uri
        FROM unnest($3::text[],$4::text[],$5::text[],$6::text[],$7::text[]) q(tenant,id,path,hash,uri)
        JOIN original_move_locations l ON l.tenant_id=q.tenant AND l.object_id=q.id
           AND l.path=q.path AND l.sha256=q.hash AND l.kind='source' AND l.location='target'
           AND l.move_id=$1 AND l.verified_pass=$1 AND l.retired_at IS NULL AND l.ordinary_cleanup_at IS NULL
        WHERE s.tenant_id=q.tenant AND s.source_id=q.id AND s.content_hash=q.hash AND s.filename=q.path
          AND s.bytes_len=l.bytes_len AND s.media_type=l.media_type
          AND NOT EXISTS(SELECT FROM source_retention r WHERE r.tenant_id=q.tenant AND r.source_id=q.id AND r.denied)")
        .bind(c.id).bind(backend)
        .bind(page.iter().map(|(i,_)|&i.tenant).collect::<Vec<_>>())
        .bind(page.iter().map(|(i,_)|&i.id).collect::<Vec<_>>())
        .bind(page.iter().map(|(i,_)|&i.path).collect::<Vec<_>>())
        .bind(page.iter().map(|(i,_)|&i.hash).collect::<Vec<_>>())
        .bind(page.iter().map(|(_,uri)|uri).collect::<Vec<_>>())
        .execute(&mut *tx).await.map_err(|_|DB)?.rows_affected();
    if n != page.len() as u64 {
        return Err("revision or retention changed, repeat reconciliation");
    }
    tx.commit().await.map_err(|_| DB)
}

pub async fn required_marker(pool: &PgPool, store: &str) -> Result<Option<String>> {
    sqlx::query_scalar::<_, Option<String>>(
        "SELECT CASE WHEN restored_store IS NULL
         THEN m.move_id::text||':'||m.marker::text ELSE restored_marker END
       FROM original_moves m JOIN original_switches s USING(move_id)
       WHERE coalesce(restored_store,target_identity)=$1 AND initialized
         AND s.phase IN ('prepared','forward','active','rollback')
       ORDER BY closed_at DESC NULLS FIRST LIMIT 1",
    )
    .bind(store)
    .fetch_optional(pool)
    .await
    .map(Option::flatten)
    .map_err(|_| DB)
}

pub async fn check_store(db: &mut PgConnection, store: &str) -> munarium_core::Result<()> {
    let valid: bool = sqlx::query_scalar(
        "SELECT restore_owner IS NULL AND (active_store IS NULL OR active_store=$1 OR
        EXISTS(SELECT FROM original_switches s JOIN original_moves m USING(move_id)
          WHERE s.move_id=g.tracking_id AND g.pause_id=s.move_id
          AND s.phase IN ('prepared','forward','rollback') AND (CASE WHEN s.target_backend='pg' THEN 'pg' ELSE m.target_identity END)=$1))
        FROM original_write_gate g WHERE singleton FOR SHARE",
    )
    .bind(store)
    .fetch_one(db)
    .await
    .map_err(|_| munarium_core::KernelError::Storage(DB.into()))?;
    if !valid {
        return Err(munarium_core::KernelError::InvalidInput(
            "wrong original store for this catalog".into(),
        ));
    }
    Ok(())
}

pub async fn verified_count(c: &Catalog) -> Result<i64> {
    sqlx::query_scalar(
        "SELECT count(*) FROM original_move_locations WHERE move_id=$1 AND location='target'
        AND verified_pass=$2 AND retired_at IS NULL AND ordinary_cleanup_at IS NULL",
    )
    .bind(c.id)
    .bind(c.pass)
    .fetch_one(&c.pool)
    .await
    .map_err(|_| DB)
}

pub async fn remaining(c: &Catalog) -> Result<(u64, u128)> {
    let mut paths = 0;
    let mut bytes = 0;
    for kind in ["source", "evidence"] {
        let mut after = (String::new(), String::new());
        loop {
            let page = c.page(kind, &after, "").await?;
            let Some(last) = page.last() else { break };
            after = (last.tenant.clone(), last.id.clone());
            let verified = reusable(c, &page).await?;
            for i in page {
                if i.denied || i.purged || i.pending && !i.spent && !i.held {
                    continue;
                }
                if !verified.contains(&(i.tenant, i.id)) {
                    paths += 1;
                    bytes += u128::try_from(i.len).map_err(|_| "invalid length")?;
                }
            }
        }
    }
    Ok((paths, bytes))
}

pub async fn retry_count(pool: &PgPool) -> Result<i64> {
    sqlx::query_scalar("SELECT count(*) FROM original_delete_retries")
        .fetch_one(pool)
        .await
        .map_err(|_| DB)
}

pub async fn retries(pool: &PgPool, after: &(String, String)) -> Result<Vec<(String, String)>> {
    sqlx::query_as(
        "SELECT tenant_id,evidence_id FROM original_delete_retries
        WHERE (tenant_id,evidence_id)>($1,$2) ORDER BY tenant_id,evidence_id LIMIT 256",
    )
    .bind(&after.0)
    .bind(&after.1)
    .fetch_all(pool)
    .await
    .map_err(|_| DB)
}

pub async fn retain_denied(c: &Catalog, i: &Item) -> Result<()> {
    let mut tx = c.pool.begin().await.map_err(|_| DB)?;
    owned(c, &mut tx).await?;
    crate::source_retention::lock_source(&mut tx, &i.tenant, &i.path)
        .await
        .map_err(|_| DB)?;
    sqlx::query("INSERT INTO original_move_locations(move_id,tenant_id,kind,object_id,location,path,bytes_len,sha256,media_type)
        SELECT $1,s.tenant_id,'source',s.source_id,'source',s.filename,s.bytes_len,s.content_hash,s.media_type
        FROM sources s JOIN source_retention r USING(tenant_id,source_id)
        WHERE s.tenant_id=$2 AND s.source_id=$3 AND r.denied AND r.cleanup_state<>'completed'
          AND NOT EXISTS(SELECT FROM original_move_locations l WHERE l.tenant_id=$2
             AND l.kind='source' AND l.object_id=$3 AND l.retired_at IS NULL AND l.ordinary_cleanup_at IS NULL AND l.move_id<>$1)
        ON CONFLICT DO NOTHING").bind(c.id).bind(&i.tenant).bind(&i.id).execute(&mut *tx).await.map_err(|_|DB)?;
    tx.commit().await.map_err(|_| DB)
}

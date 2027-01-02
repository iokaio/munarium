// SPDX-License-Identifier: Apache-2.0
//! Only the operator commands scan the installation across tenants.
use sqlx::PgPool;
use uuid::Uuid;
type Result<T> = std::result::Result<T, &'static str>;

pub struct Catalog {
    pub id: Uuid,
    pub pass: Uuid,
    pub pool: PgPool,
    pub copy: bool,
}

const DB: &str = "move catalog unavailable or incompatible";
pub async fn isolated(pool: &PgPool) -> Result<()> {
    let busy: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM original_switches WHERE closed_at IS NULL) OR EXISTS(SELECT FROM server_replica_heartbeats
        WHERE expires_at>statement_timestamp()-make_interval(secs=>$1::double precision))",
    )
    .bind(crate::fleet::UNCONFIRMED_SECS as f64)
    .fetch_one(pool)
    .await
    .map_err(|_| DB)?;
    if busy {
        Err("live or unconfirmed Server in catalog")
    } else {
        Ok(())
    }
}

impl Catalog {
    pub async fn initialize(&self, source: String, target: String) -> Result<(String, bool)> {
        if self.copy {
            sqlx::query(
                "INSERT INTO original_moves(move_id,source_identity,target_identity)
              VALUES($1,$2,$3) ON CONFLICT (move_id) DO NOTHING",
            )
            .bind(self.id)
            .bind(&source)
            .bind(&target)
            .execute(&self.pool)
            .await
            .map_err(|_| "destination already assigned or catalog unavailable")?;
        }
        let (marker,initialized):(Uuid,bool)=sqlx::query_as(
            "SELECT marker, initialized FROM original_moves WHERE move_id=$1 AND source_identity=$2 AND target_identity=$3")
            .bind(self.id).bind(&source).bind(&target).fetch_one(&self.pool).await.map_err(|_|"unknown move or changed stores")?;
        let token = format!("{}:{marker}", self.id);
        self.phase(if self.copy { "copying" } else { "verifying" })
            .await?;
        Ok((token, self.copy && !initialized))
    }

    pub async fn initialized(&self) -> Result<()> {
        sqlx::query("UPDATE original_moves SET initialized=true WHERE move_id=$1")
            .bind(self.id)
            .execute(&self.pool)
            .await
            .map_err(|_| DB)?;
        Ok(())
    }

    pub async fn phase(&self, value: &str) -> Result<()> {
        sqlx::query("UPDATE original_moves SET phase=$2,updated_at=now() WHERE move_id=$1")
            .bind(self.id)
            .bind(value)
            .execute(&self.pool)
            .await
            .map_err(|_| DB)?;
        Ok(())
    }

    pub async fn page(
        &self,
        kind: &str,
        after: &(String, String),
        backend: &str,
    ) -> Result<Vec<Item>> {
        let sql = if kind == "source" {
            "SELECT s.tenant_id tenant,s.source_id id,'source' kind,s.filename path,s.content_hash hash,
               s.media_type media,s.bytes_len len,s.storage_backend backend,coalesce(r.denied,false) denied,
               coalesce(r.hold,false) held,coalesce(r.cleanup_state='completed',false) purged,
               false expired,false pending,false spent
             FROM sources s LEFT JOIN source_retention r USING(tenant_id,source_id)
             WHERE (s.tenant_id,s.source_id)>($1,$2) ORDER BY s.tenant_id,s.source_id LIMIT 256"
        } else {
            "SELECT e.tenant_id tenant,e.evidence_id id,'evidence' kind,e.blob_path path,
               regexp_replace(e.artifact_hash,'^sha256:','') hash,e.media_type media,e.bytes_len len,
               $3::text backend,false denied,e.legal_hold held,e.purged_at IS NOT NULL OR e.state='purged' purged,
               coalesce(e.expires_at<=statement_timestamp(),false) expired,e.state='pending' pending,
               e.state='pending' AND EXISTS(SELECT FROM evidence_grants g WHERE g.tenant_id=e.tenant_id
                  AND g.evidence_id=e.evidence_id AND g.used_at IS NOT NULL) spent
             FROM evidence_artifacts e WHERE (e.tenant_id,e.evidence_id)>($1,$2)
             ORDER BY e.tenant_id,e.evidence_id LIMIT 256"
        };
        let mut query = sqlx::query_as(sql).bind(&after.0).bind(&after.1);
        if kind == "evidence" {
            query = query.bind(backend)
        }
        query.fetch_all(&self.pool).await.map_err(|_| DB)
    }

    // Both obligations and the loss of any old proof commit BEFORE a PUT,
    // including one whose outcome is unknown to this process.
    pub async fn intent(&self, item: &Item) -> Result<()> {
        let mut tx = self.pool.begin().await.map_err(|_| DB)?;
        self.intent_in(&mut tx, item).await?;
        tx.commit().await.map_err(|_| DB)
    }
    pub(crate) async fn intent_in(&self, tx: &mut sqlx::PgConnection, item: &Item) -> Result<()> {
        let n=sqlx::query("INSERT INTO original_move_locations AS m
            (move_id,tenant_id,kind,object_id,location,path,bytes_len,sha256,media_type,attempt_id)
            SELECT $1,$2,$3,$4,place,$5,$6,$7,$8,$9 FROM (VALUES ('source'),('target')) AS pair(place)
            ON CONFLICT (move_id,tenant_id,kind,object_id,location)
            DO UPDATE SET bytes_len=excluded.bytes_len,sha256=excluded.sha256,media_type=excluded.media_type,
               verified_pass=NULL,attempt_id=$9 WHERE m.path=excluded.path AND m.retired_at IS NULL AND m.ordinary_cleanup_at IS NULL AND (m.purge_requested_at IS NULL OR
                 (m.kind='evidence' AND EXISTS(SELECT FROM evidence_artifacts e WHERE e.tenant_id=$2
                     AND e.evidence_id=$4 AND e.legal_hold AND e.purged_at IS NULL)))")
            .bind(self.id).bind(&item.tenant).bind(&item.kind).bind(&item.id).bind(&item.path)
            .bind(item.len).bind(&item.hash).bind(&item.media).bind(self.pass).execute(tx).await.map_err(|_|DB)?.rows_affected();
        if n != 2 {
            return Err("path changed or cleanup pending");
        }
        Ok(())
    }

    pub async fn receipt(&self, item: &Item) -> Result<()> {
        let n=sqlx::query("UPDATE original_move_locations SET verified_pass=$1,attempt_id=NULL
            WHERE move_id=$2 AND tenant_id=$3 AND kind=$4 AND object_id=$5 AND path=$6
            AND bytes_len=$7 AND sha256=$8 AND media_type=$9 AND retired_at IS NULL AND ordinary_cleanup_at IS NULL AND purge_requested_at IS NULL")
            .bind(self.pass).bind(self.id).bind(&item.tenant).bind(&item.kind).bind(&item.id)
            .bind(&item.path).bind(item.len).bind(&item.hash).bind(&item.media)
            .execute(&self.pool).await.map_err(|_|DB)?.rows_affected();
        if n != 2 {
            return Err("both obligations required");
        }
        Ok(())
    }

    // A denied original may have reached the target before publication.
    // Its obligation explains that key but cannot replace a missing verified key.
    pub async fn extra(&self, keys: Vec<String>) -> Result<(i64, i64)> {
        sqlx::query_as("SELECT count(*) FILTER(WHERE NOT (x.verified OR x.denied)),
                count(*) FILTER(WHERE x.verified)
          FROM unnest($1::text[]) AS listed(key)
          CROSS JOIN LATERAL (
            SELECT coalesce(bool_or(l.verified_pass=$3 AND (l.purge_requested_at IS NULL OR $2=$3)),false) verified,
              coalesce(bool_or($2=$3 AND r.denied),false) denied
            FROM original_move_locations l
            LEFT JOIN source_retention r ON l.kind='source' AND r.tenant_id=l.tenant_id AND r.source_id=l.object_id
            WHERE l.move_id=$2 AND l.location='target' AND l.retired_at IS NULL AND l.ordinary_cleanup_at IS NULL
             AND l.tenant_id=split_part(key,'/',1) AND l.path=substr(key,strpos(key,'/')+1)
             AND strpos(key,'/')>0) x")
            .bind(keys).bind(self.id).bind(self.pass).fetch_one(&self.pool).await.map_err(|_|DB)
    }

    pub async fn outstanding(&self) -> Result<(i64, i64, i64)> {
        sqlx::query_as(
            "SELECT count(*),count(*) FILTER (WHERE purge_requested_at IS NOT NULL),
            count(*) FILTER (WHERE verified_pass IS DISTINCT FROM $2 AND
            ($1<>$2 OR kind<>'source' OR NOT EXISTS(SELECT FROM source_retention r WHERE
             r.tenant_id=original_move_locations.tenant_id AND r.source_id=original_move_locations.object_id AND r.denied)))
            FROM original_move_locations WHERE move_id=$1 AND retired_at IS NULL AND ordinary_cleanup_at IS NULL",
        )
        .bind(self.id)
        .bind(self.pass)
        .fetch_one(&self.pool)
        .await
        .map_err(|_| DB)
    }
}

pub async fn lock(pool: &PgPool) -> Result<sqlx::Transaction<'static, sqlx::Postgres>> {
    // One transaction-scoped lock per catalog. Receipts commit separately
    // so a lost process cannot lose a successful or uncertain PUT.
    let mut lock = pool.begin().await.map_err(|_| "database unavailable")?;
    sqlx::query("LOCK TABLE original_moves IN SHARE UPDATE EXCLUSIVE MODE NOWAIT")
        .execute(&mut *lock)
        .await
        .map_err(|_| "another move is active or migration 0155 is missing")?;
    sqlx::query("LOCK TABLE sources, source_blobs, source_retention, evidence_artifacts, evidence_grants IN SHARE MODE NOWAIT")
        .execute(&mut *lock).await.map_err(|_|"catalog in use")?;

    Ok(lock)
}
pub async fn check_lock(lock: &mut sqlx::PgConnection) -> Result<()> {
    sqlx::query("SELECT 1")
        .execute(lock)
        .await
        .map_err(|_| "catalog lock lost")?;
    Ok(())
}
pub async fn finish(
    mut lock: sqlx::Transaction<'_, sqlx::Postgres>,
    id: Uuid,
    ok: bool,
) -> Result<()> {
    sqlx::query("UPDATE original_moves SET phase=$2,updated_at=now() WHERE move_id=$1")
        .bind(id)
        .bind(if ok { "verified" } else { "blocked" })
        .execute(&mut *lock)
        .await
        .map_err(|_| "catalog lock lost")?;
    lock.commit().await.map_err(|_| "lock release failed")?;
    Ok(())
}

pub async fn blockers(pool: &PgPool) -> Result<(i64, bool)> {
    let denied = sqlx::query_scalar(
        "SELECT count(*) FROM source_retention WHERE denied AND cleanup_state<>'completed'",
    )
    .fetch_one(pool)
    .await
    .map_err(|_| "denial count unavailable")?;
    let expired: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM evidence_artifacts WHERE purged_at IS NULL
        AND NOT legal_hold AND expires_at<=statement_timestamp())",
    )
    .fetch_one(pool)
    .await
    .map_err(|_| "expiry count unavailable")?;
    Ok((denied, expired))
}

#[derive(sqlx::FromRow)]
pub struct Item {
    pub tenant: String,
    pub id: String,
    pub kind: String,
    pub path: String,
    pub media: String,
    pub len: i64,
    pub hash: String,
    pub backend: String,
    pub denied: bool,
    pub held: bool,
    pub purged: bool,
    pub expired: bool,
    pub pending: bool,
    pub spent: bool,
}

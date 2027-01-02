// SPDX-License-Identifier: Apache-2.0
//! An explicit retirement accounts only for inactive bytes. The ordinary
//! cleanup paths remain responsible for completing source and evidence purges.
use crate::original_switch::check_fleet;
use sqlx::PgPool;
use uuid::Uuid;
type Result<T> = std::result::Result<T, &'static str>;
pub const ACTIVE_COPY: &str =
    "owner must remove the denied copy, versions and upload parts on the active store first";
const DB: &str = "cannot check retirement, check migration 0167";
const BLOCKED: &str =
    "move still open, wrong store, active location or recovery deadline has not passed";

#[derive(sqlx::FromRow, Debug, Clone)]
pub struct Entry {
    pub tenant_id: String,
    pub kind: String,
    pub object_id: String,
    pub path: String,
    pub sha256: String,
    pub bytes_len: i64,
}

pub struct Retirement {
    pub id: Uuid,
    pub location: String,
    pub inactive: String,
    pub actor: String,
    pub whole: bool,
    pub expected_active: String,
    pub minimum_seconds: f64,
}

// The close timestamp is written before commit. A later statement can
// see only committed closures. Also recover a crash between the statements.
pub(crate) async fn observe(pool: &PgPool) -> Result<()> {
    sqlx::query(
        "UPDATE original_switches SET release_observed_at=clock_timestamp()
        WHERE closed_at IS NOT NULL AND release_observed_at IS NULL",
    )
    .execute(pool)
    .await
    .map_err(|_| DB)?;
    Ok(())
}

impl Retirement {
    pub async fn page(&self, pool: &PgPool, after: (&str, &str, &str)) -> Result<Vec<Entry>> {
        sqlx::query_as(
            "SELECT tenant_id,kind,object_id,path,sha256,bytes_len
             FROM original_move_locations WHERE move_id=$1 AND location=$2
             AND (tenant_id,kind,object_id)>($3,$4,$5)
             AND retired_at IS NULL AND ordinary_cleanup_at IS NULL
             ORDER BY tenant_id,kind,object_id LIMIT 128",
        )
        .bind(self.id)
        .bind(&self.location)
        .bind(after.0)
        .bind(after.1)
        .bind(after.2)
        .fetch_all(pool)
        .await
        .map_err(|_| DB)
    }

    pub async fn find(&self, pool: &PgPool, t: &str, kind: &str, id: &str) -> Result<Entry> {
        sqlx::query_as(
            "SELECT tenant_id,kind,object_id,path,sha256,bytes_len
            FROM original_move_locations WHERE move_id=$1 AND location=$2 AND tenant_id=$3
            AND kind=$4 AND object_id=$5 AND retired_at IS NULL AND ordinary_cleanup_at IS NULL",
        )
        .bind(self.id)
        .bind(&self.location)
        .bind(t)
        .bind(kind)
        .bind(id)
        .fetch_optional(pool)
        .await
        .map_err(|_| DB)?
        .ok_or("no open location for this object")
    }

    async fn check(&self, tx: &mut sqlx::PgConnection) -> Result<String> {
        let active:Option<String>=sqlx::query_scalar("SELECT active_store FROM original_write_gate
            WHERE singleton AND tracking_id IS NULL AND pause_id IS NULL AND active_store<>$1 FOR SHARE")
            .bind(&self.inactive).fetch_optional(&mut *tx).await.map_err(|_|DB)?;
        let active = active
            .filter(|a| a == &self.expected_active)
            .ok_or(BLOCKED)?;
        let ok=sqlx::query("SELECT FROM original_switches s JOIN original_moves m USING(move_id)
            WHERE s.move_id=$1 AND s.closed_at IS NOT NULL
            AND (NOT $4 OR NOT EXISTS(
              SELECT FROM original_switches other JOIN original_moves om USING(move_id)
              WHERE (om.source_identity=$3 OR (CASE WHEN other.target_backend='pg' THEN 'pg' ELSE coalesce(om.restored_store,om.target_identity) END)=$3)
                AND (other.release_observed_at IS NULL OR
                    extract(epoch FROM clock_timestamp()-other.release_observed_at)<greatest(other.recovery_seconds::double precision,$5::double precision))))
            AND (($2='source' AND m.source_identity=$3) OR
                ($2='target' AND CASE WHEN s.target_backend='pg' THEN 'pg' ELSE coalesce(m.restored_store,m.target_identity) END=$3))")
            .bind(self.id).bind(&self.location).bind(&self.inactive).bind(self.whole).bind(self.minimum_seconds)
            .fetch_optional(&mut *tx).await.map_err(|_|DB)?;
        if ok.is_none() {
            return Err(BLOCKED);
        }
        check_fleet(tx, &active, true, false).await?;
        Ok(active)
    }
}

impl Retirement {
    pub async fn pg_rows_remain(&self, pool: &PgPool) -> Result<bool> {
        sqlx::query_scalar("SELECT EXISTS(SELECT FROM source_blobs)")
            .fetch_one(pool)
            .await
            .map_err(|_| DB)
    }
}

// Operator-only keyset page across the catalog. No identifiers are exposed
// by the metrics endpoint.
pub async fn pending(
    pool: &PgPool,
    after: &(String, String),
) -> Result<Vec<(String, String, bool, Vec<String>)>> {
    sqlx::query_as("SELECT r.tenant_id,r.source_id,r.cleanup_state='pending',x.external
      FROM source_retention r CROSS JOIN LATERAL (
        SELECT coalesce(array_agg(DISTINCT physical ORDER BY physical) FILTER(WHERE physical<>'pg'),ARRAY[]::text[]) AS external
        FROM (SELECT CASE WHEN l.location='source' THEN m.source_identity
               WHEN sw.target_backend='pg' THEN 'pg' ELSE coalesce(m.restored_store,m.target_identity) END physical
           FROM original_move_locations l JOIN original_moves m USING(move_id)
           LEFT JOIN original_switches sw USING(move_id)
           WHERE l.tenant_id=r.tenant_id AND l.kind='source' AND l.object_id=r.source_id
             AND l.retired_at IS NULL AND l.ordinary_cleanup_at IS NULL) copies
        HAVING count(*)>0
      ) x WHERE (r.tenant_id,r.source_id)>($1,$2) AND r.denied
      ORDER BY r.tenant_id,r.source_id LIMIT 128")
        .bind(&after.0).bind(&after.1).fetch_all(pool).await.map_err(|_|DB)
}

// Compare the current authority with the immutable revision recorded for
// this location. A purge request alone never grants removal.
async fn authorize(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    entry: &Entry,
    whole: bool,
) -> Result<bool> {
    let (t, id) = (&entry.tenant_id, &entry.object_id);
    if entry.kind == "source" {
        crate::source_retention::lock_source(tx, t, &entry.path)
            .await
            .map_err(|_| DB)?;
        let (held,denied,erase,owners,external):(bool,bool,bool,i64,bool)=sqlx::query_as(
          "SELECT coalesce(r.hold,false),coalesce(r.denied,false),coalesce(r.cleanup_state='pending',false),
                  (SELECT count(*) FROM collection_sources cs WHERE cs.tenant_id=$1 AND cs.source_id=$2),s.storage_backend<>'pg'
             FROM sources s LEFT JOIN source_retention r USING(tenant_id,source_id)
            WHERE s.tenant_id=$1 AND s.source_id=$2 AND s.filename=$3
              FOR SHARE OF s")
            .bind(t).bind(id).bind(&entry.path)
            .fetch_optional(&mut **tx).await.map_err(|_|DB)?.ok_or("source revision changed")?;
        if held {
            return Err("source on hold");
        }
        if denied && owners > 1 {
            return Err("multiple collection owners");
        }
        if whole && denied {
            return Err("denied source requires individual erasure authority");
        }
        // A frozen external address is not owner authority for a
        // PostgreSQL original recorded by a closed switch.
        if !whole
            && (!denied
                || (!erase
                    && (!external
                        || crate::source_retention::returned_to_pg(tx, t, id, &entry.path)
                            .await
                            .map_err(|_| DB)?)))
        {
            return Err("no authorized erasure of a denied source");
        }
        // The denial is permanent for this tenant and path, including
        // versions written after the original transfer.
        return Ok(denied);
    } else if entry.kind == "evidence" {
        let (held,due):(bool,bool)=sqlx::query_as(
          "SELECT legal_hold,coalesce(expires_at<=clock_timestamp() AND state='committed',false)
             FROM evidence_artifacts WHERE tenant_id=$1 AND evidence_id=$2 AND blob_path=$3
              AND regexp_replace(artifact_hash,'^sha256:','')=$4 AND bytes_len=$5 AND purged_at IS NULL AND state<>'purged'
              FOR UPDATE")
            .bind(t).bind(id).bind(&entry.path).bind(&entry.sha256).bind(entry.bytes_len)
            .fetch_optional(&mut **tx).await.map_err(|_|DB)?.ok_or("evidence revision changed")?;
        if held {
            return Err("evidence on hold");
        }
        if !whole && !due && sqlx::query("SELECT FROM original_delete_retries WHERE tenant_id=$1 AND evidence_id=$2 FOR SHARE")
            .bind(t).bind(id).fetch_optional(&mut **tx).await.map_err(|_|DB)?.is_none(){
            return Err("evidence has not expired and has no authorized DELETE");
        }
    } else {
        return Err("invalid object kind");
    }
    Ok(false)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Proof {
    Inspect,
    Postgres,
    Absent,
    Declared,
    VersionsDeclared,
    Lost,
}
impl Proof {
    pub fn description(self) -> &'static str {
        match self{
            Self::Inspect=>"eligible for retirement",
            Self::Postgres=>"PostgreSQL removal verified",
            Self::Absent=>"absence verified",
            Self::Lost=>"permanent store loss declared by the operator, not verified",
            Self::Declared=>"declared, not verified",
            Self::VersionsDeclared=>"current object absent, older versions not checked. Owner declared removal of versions and upload parts",
        }
    }
}

impl Retirement {
    pub async fn validate(&self, pool: &PgPool) -> Result<String> {
        observe(pool).await?;
        let mut tx = pool.begin().await.map_err(|_| DB)?;
        let store = self.check(&mut tx).await?;
        tx.commit().await.map_err(|_| DB)?;
        Ok(store)
    }

    pub async fn close(
        &self,
        pool: &PgPool,
        entry: &Entry,
        proof: Proof,
        active_absence: Option<Proof>,
    ) -> Result<()> {
        let mut tx = pool.begin().await.map_err(|_| DB)?;
        let active = self.check(&mut tx).await?;
        let denied = authorize(&mut tx, entry, self.whole).await?;
        let t = &entry.tenant_id;
        let id = &entry.object_id;
        let valid=sqlx::query_scalar::<_, bool>("SELECT created_pg FROM original_move_locations
          WHERE tenant_id=$1 AND kind=$2 AND object_id=$3 AND move_id=$4 AND location=$5
            AND path=$6 AND sha256=$7 AND bytes_len=$8 AND retired_at IS NULL AND ordinary_cleanup_at IS NULL FOR UPDATE")
            .bind(t).bind(&entry.kind).bind(id).bind(self.id).bind(&self.location)
            .bind(&entry.path).bind(&entry.sha256).bind(entry.bytes_len)
            .fetch_optional(&mut *tx).await.map_err(|_|DB)?;
        let created = valid.ok_or("location already closed or changed")?;
        if denied && proof == Proof::Declared {
            return Err("cannot verify removal of the denied original");
        }
        let active_proof = if denied
            && active != "pg"
            && sqlx::query(
                "SELECT FROM original_move_locations l JOIN original_moves m USING(move_id)
              WHERE l.tenant_id=$1 AND l.kind='source' AND l.object_id=$2 AND l.retired_at IS NULL
                AND l.ordinary_cleanup_at IS NULL AND
                CASE WHEN l.location='source' THEN m.source_identity ELSE coalesce(m.restored_store,m.target_identity) END=$3",
            )
            .bind(t)
            .bind(id)
            .bind(&active)
            .fetch_optional(&mut *tx)
            .await
            .map_err(|_| DB)?
            .is_some()
        {
            match active_absence {
                Some(p @ (Proof::Absent | Proof::VersionsDeclared)) => p.description(),
                _ => return Err(ACTIVE_COPY),
            }
        } else {
            "returned to ordinary cleanup"
        };
        if proof == Proof::Inspect {
            return Ok(());
        }
        if (self.inactive == "pg") != (proof == Proof::Postgres) {
            return Err("wrong retirement proof");
        }
        if proof == Proof::Postgres {
            let name = format!("{t}/{}", entry.path);
            sqlx::query(
                "DELETE FROM source_blobs WHERE tenant_id=$1 AND blob_name=$2
                      AND ($5 OR (octet_length(bytes)::bigint=$3 AND encode(sha256(bytes),'hex')=$4))",
            )
            .bind(t)
            .bind(&name)
            .bind(entry.bytes_len)
            .bind(&entry.sha256)
            // Rollback can leave a previous upload at a target created
            // by this move if the next attempt stopped before its PUT.
            .bind(denied || (self.whole && self.location == "target" && created))
            .execute(&mut *tx)
            .await
            .map_err(|_| DB)?;
            if sqlx::query("SELECT FROM source_blobs WHERE tenant_id=$1 AND blob_name=$2")
                .bind(t)
                .bind(&name)
                .fetch_optional(&mut *tx)
                .await
                .map_err(|_| DB)?
                .is_some()
            {
                return Err("stored PostgreSQL bytes differ from the recorded revision");
            }
        }
        sqlx::query("UPDATE original_move_locations SET retired_at=clock_timestamp(),declared_by=$6,retirement_proof=$7
            WHERE tenant_id=$1 AND kind=$2 AND object_id=$3 AND move_id=$4 AND location=$5")
            .bind(t).bind(&entry.kind).bind(id).bind(self.id).bind(&self.location)
            .bind(&self.actor).bind(proof.description()).execute(&mut *tx).await.map_err(|_|DB)?;
        // Only when every outstanding copy refers to the active store
        // can ordinary cleanup again be the sole authority for this path.
        sqlx::query("WITH outstanding AS (
              SELECT l.move_id,l.location,CASE WHEN l.location='source' THEN m.source_identity
                WHEN s.target_backend='pg' THEN 'pg' ELSE coalesce(m.restored_store,m.target_identity) END AS physical
              FROM original_move_locations l JOIN original_moves m USING(move_id)
                LEFT JOIN original_switches s USING(move_id)
              WHERE l.tenant_id=$1 AND l.kind=$2 AND l.object_id=$3 AND l.retired_at IS NULL
                AND l.ordinary_cleanup_at IS NULL)
            UPDATE original_move_locations SET ordinary_cleanup_at=clock_timestamp(),declared_by=$5,retirement_proof=$6
              WHERE tenant_id=$1 AND kind=$2 AND object_id=$3 AND retired_at IS NULL AND ordinary_cleanup_at IS NULL
                AND NOT EXISTS(SELECT FROM outstanding WHERE physical IS DISTINCT FROM $4)")
            .bind(t).bind(&entry.kind).bind(id).bind(active).bind(&self.actor).bind(active_proof).execute(&mut *tx).await.map_err(|_|DB)?;
        tx.commit().await.map_err(|_| DB)
    }
}

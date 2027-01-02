// SPDX-License-Identifier: Apache-2.0
//! Placement and retirement of complete audit ranges across tenants.
use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

pub async fn analyze(pool: &PgPool) -> sqlx::Result<()> {
    let mut tx = pool.begin().await?;
    let pending:Option<i64>=sqlx::query_scalar("SELECT requested FROM interaction_statistics
        WHERE completed<requested AND pg_try_advisory_xact_lock(hashtext('munarium:audit-statistics'))")
        .fetch_optional(&mut *tx).await?;
    if let Some(generation) = pending {
        sqlx::query("SET LOCAL lock_timeout='100ms'")
            .execute(&mut *tx)
            .await?;
        sqlx::query("ANALYZE interactions")
            .execute(&mut *tx)
            .await?;
        sqlx::query("UPDATE interaction_statistics SET completed=$1")
            .bind(generation)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await
}

pub async fn placements(
    pool: &PgPool,
    stamps: &[chrono::DateTime<chrono::Utc>],
) -> sqlx::Result<Vec<Option<Uuid>>> {
    sqlx::query_scalar(
        "SELECT p.prefix FROM unnest($1::timestamptz[]) WITH ORDINALITY AS t(at_time,n)
         LEFT JOIN LATERAL (SELECT prefix,lower_at FROM interaction_body_ranges
         WHERE NOT detached AND upper_at>t.at_time ORDER BY upper_at LIMIT 1) p
         ON p.lower_at<=t.at_time ORDER BY t.n",
    )
    .bind(stamps)
    .fetch_all(pool)
    .await
}

pub async fn attached(db: &PgPool, ranges: &[Uuid]) -> sqlx::Result<bool> {
    sqlx::query_scalar(
        "SELECT NOT EXISTS (
                SELECT FROM unnest($1::uuid[]) p WHERE NOT EXISTS (
                  SELECT FROM interaction_body_ranges r WHERE r.prefix=p AND NOT r.detached))",
    )
    .bind(ranges)
    .fetch_one(db)
    .await
}

pub async fn policy(pool: &PgPool) -> sqlx::Result<Option<(Uuid, String)>> {
    sqlx::query_as("SELECT installation,destination FROM interaction_body_policy WHERE provisioned")
        .fetch_optional(pool)
        .await
}

pub async fn register(pool: &PgPool, destination: &str) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO interaction_body_policy(destination) VALUES ($1) ON CONFLICT DO NOTHING",
    )
    .bind(destination)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn lock(
    tx: &mut Transaction<'_, Postgres>,
    destination: &str,
) -> sqlx::Result<(Uuid, i64, bool, bool)> {
    sqlx::query_as(
        "SELECT installation,counter,provisioned,stopped FROM interaction_body_policy WHERE destination=$1 FOR UPDATE")
        .bind(destination).fetch_one(&mut **tx).await
}

pub async fn provision(tx: &mut Transaction<'_, Postgres>) -> sqlx::Result<()> {
    sqlx::query("UPDATE interaction_body_policy SET provisioned=true")
        .execute(&mut **tx)
        .await?;
    Ok(())
}

pub async fn placement(tx: &mut Transaction<'_, Postgres>, enable: bool) -> sqlx::Result<()> {
    sqlx::query("SELECT interaction_body_placement($1)")
        .bind(enable)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

pub async fn resume(tx: &mut Transaction<'_, Postgres>, next: i64) -> sqlx::Result<()> {
    sqlx::query("UPDATE interaction_body_policy SET counter=$1,stopped=false")
        .bind(next)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

pub async fn due(
    pool: &PgPool,
    window: f64,
) -> sqlx::Result<Option<(Transaction<'static, Postgres>, Uuid, i64)>> {
    let mut tx = pool.begin().await?;
    let Some((counter,stopped))=sqlx::query_as::<_,(i64,bool)>(
        "SELECT counter,stopped FROM interaction_body_policy WHERE provisioned FOR UPDATE SKIP LOCKED")
        .fetch_optional(&mut *tx).await? else{return Ok(None)};
    if stopped {
        return Err(sqlx::Error::Protocol("sweep stopped".into()));
    }
    sqlx::query("WITH batch AS (
        SELECT prefix FROM interaction_body_ranges WHERE detached AND finished_at IS NULL
        AND (observed_at IS NULL OR eligible_at < observed_at + make_interval(secs=>$1))
        ORDER BY eligible_at NULLS FIRST LIMIT 64)
        UPDATE interaction_body_ranges r SET observed_at=coalesce(observed_at,statement_timestamp()),
        eligible_at=coalesce(observed_at,statement_timestamp())+make_interval(secs=>$1)
        FROM batch WHERE batch.prefix=r.prefix")
        .bind(window).execute(&mut *tx).await?;
    let due: Option<Uuid> = sqlx::query_scalar(
        "SELECT prefix FROM interaction_body_ranges WHERE detached AND finished_at IS NULL
        AND eligible_at<=now() AND observed_at+make_interval(secs=>$1)<=now()
        AND (recheck_at IS NULL OR recheck_at<=now()) ORDER BY eligible_at LIMIT 1",
    )
    .bind(window)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(prefix) = due else {
        tx.commit().await?;
        return Ok(None);
    };
    Ok(Some((tx, prefix, counter)))
}

pub async fn stop(mut tx: Transaction<'_, Postgres>) -> sqlx::Result<()> {
    sqlx::query("UPDATE interaction_body_policy SET stopped=true")
        .execute(&mut *tx)
        .await?;
    tx.commit().await
}
pub async fn confirm(
    pool: &PgPool,
    mut tx: Transaction<'_, Postgres>,
    prefix: Uuid,
    number: i64,
    window: f64,
) -> sqlx::Result<Option<(Transaction<'static, Postgres>, bool)>> {
    sqlx::query("UPDATE interaction_body_policy SET counter=$1")
        .bind(number)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;

    // The prefix is never reused. The statement trigger rejects late links.
    // Wait even for the detached table to disappear. No lock on interactions
    // or range preparation is held across a storage operation.
    let mut tx = pool.begin().await?;
    let ready:Option<bool>=sqlx::query_scalar(
        "SELECT r.recheck_at IS NOT NULL FROM interaction_body_policy p,interaction_body_ranges r
        WHERE p.counter=$1 AND NOT p.stopped AND r.prefix=$2 AND r.detached
          AND r.finished_at IS NULL AND r.eligible_at<=now()
          AND r.observed_at+make_interval(secs=>$3)<=now()
          AND NOT EXISTS (SELECT FROM interaction_retirements WHERE upper_at=r.upper_at)
          AND NOT EXISTS (SELECT FROM interaction_ranges WHERE relation_name=r.relation_name)
          AND NOT EXISTS (SELECT FROM interaction_holds WHERE created_at>=r.lower_at AND created_at<r.upper_at)
          AND NOT EXISTS (SELECT FROM interaction_admissions WHERE created_at>=r.lower_at AND created_at<r.upper_at)
        FOR UPDATE OF p,r").bind(number).bind(prefix).bind(window).fetch_optional(&mut *tx).await?;
    let Some(rechecked) = ready else {
        return Ok(None);
    };
    Ok(Some((tx, rechecked)))
}
pub async fn progress(
    mut tx: Transaction<'_, Postgres>,
    prefix: Uuid,
    deleted: i64,
    delay: f64,
    rechecked: bool,
) -> sqlx::Result<()> {
    sqlx::query(
        "UPDATE interaction_body_ranges SET removed=removed+$2,
        recheck_at=CASE WHEN $2=0 THEN clock_timestamp()+make_interval(secs=>$3) END,
        finished_at=CASE WHEN $2=0 AND $4 THEN clock_timestamp() END WHERE prefix=$1",
    )
    .bind(prefix)
    .bind(deleted)
    .bind(delay)
    .bind(rechecked)
    .execute(&mut *tx)
    .await?;
    tx.commit().await
}

// The operator runs this against one closed range with writers quiescent.
// Server metrics and ordinary requests never list a bucket or scan history.
pub struct Inventory(Transaction<'static, Postgres>);
impl Inventory {
    pub async fn new(pool: &PgPool) -> sqlx::Result<Self> {
        let mut tx = pool.begin().await?;
        sqlx::query("CREATE TEMP TABLE audit_body_inventory(object_id uuid PRIMARY KEY,size_bytes bigint NOT NULL) ON COMMIT DROP")
    .execute(&mut *tx).await?;
        Ok(Self(tx))
    }
    pub async fn add(&mut self, page: Vec<(Uuid, u64)>) -> sqlx::Result<()> {
        let (ids, sizes): (Vec<_>, Vec<_>) = page.into_iter().map(|(k, v)| (k, v as i64)).unzip();
        sqlx::query(
            "INSERT INTO audit_body_inventory SELECT * FROM unnest($1::uuid[],$2::bigint[])",
        )
        .bind(ids)
        .bind(sizes)
        .execute(&mut *self.0)
        .await?;
        Ok(())
    }
    pub async fn totals(&mut self, prefix: Uuid) -> sqlx::Result<(i64, i64)> {
        let (start,end):(chrono::DateTime<chrono::Utc>,chrono::DateTime<chrono::Utc>)=sqlx::query_as(
    "SELECT greatest(lower_at,'0001-01-01'::timestamptz),upper_at FROM interaction_body_ranges WHERE prefix=$1 AND NOT detached AND upper_at<now() FOR SHARE")
   .bind(prefix).fetch_one(&mut *self.0).await?;
        sqlx::query_as("WITH linked AS (
      SELECT DISTINCT (side->>'object')::uuid AS object_id FROM interactions
      CROSS JOIN LATERAL (VALUES (body_links->'request'),(body_links->'response')) s(side)
      WHERE created_at>=$1 AND created_at<$2 AND body_links->>'range'=$3 AND side->>'object' IS NOT NULL)
    SELECT coalesce(sum(size_bytes) FILTER(WHERE l.object_id IS NULL),0)::bigint,
       count(*) FILTER(WHERE i.object_id IS NULL)
    FROM audit_body_inventory i FULL JOIN linked l USING(object_id)")
    .bind(start).bind(end).bind(prefix.to_string()).fetch_one(&mut *self.0).await
    }
}

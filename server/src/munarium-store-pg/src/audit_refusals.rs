// SPDX-License-Identifier: Apache-2.0
//! Cumulative counts make replay safe after a lost commit acknowledgement.
use chrono::{DateTime, Utc};
use sqlx::PgPool;
use uuid::Uuid;

#[derive(Clone, Ord, PartialOrd, Eq, PartialEq)]
pub struct Bucket {
    pub tenant: String,
    pub reason: &'static str,
    pub minute: DateTime<Utc>,
}

pub type Interval = (DateTime<Utc>, DateTime<Utc>);

pub async fn checkpoint(
    pool: &PgPool,
    generation: Uuid,
    at: DateTime<Utc>,
    finished: bool,
    gap: Option<Interval>,
    rows: &[(Bucket, i64)],
) -> Result<(), sqlx::Error> {
    let mut tx = pool.begin().await?;
    // A peer that first observes a missing heartbeat bounds the possible
    // gap. If the writer returns, its next checkpoint reconciles the gap.
    sqlx::query(
        "UPDATE audit_writer_generations SET expired_at=now()
        WHERE finished_at IS NULL AND expired_at IS NULL
          AND flushed_at < now() - interval '2 minutes'",
    )
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO audit_writer_generations AS g
        (generation,started_at,flushed_at,finished_at,uncertain_from,uncertain_until)
        VALUES ($1,$2,$2,CASE WHEN $3 THEN $2 END,$4,$5)
        ON CONFLICT (generation) DO UPDATE SET
        expired_at=NULL,flushed_at=greatest(g.flushed_at,excluded.flushed_at),
        finished_at=coalesce(g.finished_at,excluded.finished_at),
        uncertain_from=least(g.uncertain_from,excluded.uncertain_from),
        uncertain_until=greatest(g.uncertain_until,excluded.uncertain_until)",
    )
    .bind(generation)
    .bind(at)
    .bind(finished)
    .bind(gap.map(|g| g.0))
    .bind(gap.map(|g| g.1))
    .execute(&mut *tx)
    .await?;
    // Four parameters per row, plus the generation. Bound each statement well
    // below the PostgreSQL bind limit even on a very large installation.
    for chunk in rows.chunks(1024) {
        let mut query = sqlx::QueryBuilder::new(
            "INSERT INTO audit_refusals AS r
            (generation,tenant_id,reason,minute,refused) ",
        );
        query.push_values(chunk, |mut b, (key, total)| {
            b.push_bind(generation)
                .push_bind(&key.tenant)
                .push_bind(key.reason)
                .push_bind(key.minute)
                .push_bind(*total);
        });
        query.push(
            " ON CONFLICT (generation,tenant_id,reason,minute)
                DO UPDATE SET refused=greatest(r.refused,excluded.refused)",
        );
        query.build().execute(&mut *tx).await?;
    }
    tx.commit().await
}

/// Writer lifetimes are process-wide. Never include a tenant, instance
/// name or refusal count in the coverage warning. A recovered heartbeat
/// closes a temporary gap once its cumulative counts have been reconciled.
pub struct Coverage {
    pub gaps: Vec<Interval>,
    pub remaining: i64,
}

/// Endpoints come from PostgreSQL created_at::text on the displayed page.
pub async fn uncertainty(
    pool: &PgPool,
    oldest: &str,
    newest: &str,
) -> Result<Coverage, sqlx::Error> {
    let rows: Vec<(DateTime<Utc>, DateTime<Utc>, i64)> = sqlx::query_as(
        "SELECT lo,hi,count(*) OVER () FROM (
        SELECT uncertain_from AS lo, uncertain_until AS hi
        FROM audit_writer_generations WHERE uncertain_from IS NOT NULL
        UNION ALL
        SELECT flushed_at, coalesce(expired_at,now()) FROM audit_writer_generations
        WHERE finished_at IS NULL AND flushed_at < now() - interval '2 minutes'
    ) AS gaps WHERE hi >= $1::text::timestamptz AND lo <= $2::text::timestamptz
    ORDER BY lo DESC, hi DESC LIMIT 5",
    )
    .bind(oldest)
    .bind(newest)
    .fetch_all(pool)
    .await?;
    let remaining = rows.first().map_or(0, |r| r.2 - rows.len() as i64);
    Ok(Coverage {
        remaining,
        gaps: rows.into_iter().map(|(lo, hi, _)| (lo, hi)).collect(),
    })
}

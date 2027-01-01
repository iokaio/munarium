// SPDX-License-Identifier: Apache-2.0
//! One read-only snapshot per refresh. No tenant, invocation or payload data.
use sqlx::PgPool;
use uuid::Uuid;

/// One row per live worker boot, plus unassigned work when present.
/// Keep runs assigned to missing boots so the caller can reject an
/// incomplete view. Cleanup holds are separate from runnable work.
#[derive(Default, sqlx::FromRow)]
pub struct QueueLoad {
    pub worker: Option<Uuid>,
    pub large_capable: Option<bool>,
    pub standard: i64,
    pub large: i64,
    pub claimed: i64,
    pub sealed: i64,
    pub cleanup: i64,
    pub oldest_standard: f64,
    pub oldest_large: f64,
}

pub async fn load(pool: &PgPool, queue: i64) -> sqlx::Result<Vec<QueueLoad>> {
    sqlx::query_as(
        "WITH demand AS (
             SELECT worker,
                count(*) FILTER (WHERE profile='standard' AND state<>'cleanup') AS standard,
                count(*) FILTER (WHERE profile='large' AND state<>'cleanup') AS large,
                count(*) FILTER (WHERE state='claimed') AS claimed,
                count(*) FILTER (WHERE state='sealed') AS sealed,
                count(*) FILTER (WHERE state='cleanup') AS cleanup,
                min(queued_at) FILTER (WHERE state='waiting' AND profile='standard') AS first_s,
                min(queued_at) FILTER (WHERE state='waiting' AND profile='large') AS first_l
             FROM cq_run
             WHERE queue_id=$1 AND state<>'preparing' AND expire_at>statement_timestamp()
             GROUP BY worker
         ), live AS (
             SELECT worker, large_capable FROM cq_worker
             WHERE queue_id=$1 AND alive_until>statement_timestamp()
         )
         SELECT worker, large_capable,
                coalesce(standard,0) AS standard, coalesce(large,0) AS large,
                coalesce(claimed,0) AS claimed, coalesce(sealed,0) AS sealed,
                coalesce(cleanup,0) AS cleanup,
                coalesce(extract(epoch FROM statement_timestamp()-first_s),0)::float8 AS oldest_standard,
                coalesce(extract(epoch FROM statement_timestamp()-first_l),0)::float8 AS oldest_large
         FROM live FULL JOIN demand USING(worker)",
    )
    .bind(queue)
    .fetch_all(pool)
    .await
}

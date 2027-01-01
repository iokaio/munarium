// SPDX-License-Identifier: Apache-2.0
//! Registration and liveness of Code Mode queue participants.
//! The caller checks the stored policy before adding an owner and commits
//! both changes together. A mismatch rolls back the entire registration.
use super::queue::Owner;
use chrono::{DateTime, Utc};
use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

pub struct Policy<'a> {
    pub name: &'a str,
    pub waiting: i32,
    pub tenant: i32,
    pub token: i32,
    pub wait_ms: i32,
    pub configured: [i32; 3],
    pub per_server: i32,
}

/// Epoch, wait, configured queue, tenant and token limits, and per-server allowance.
pub type StoredPolicy = (i64, i32, Option<i32>, Option<i32>, Option<i32>, Option<i32>);

pub async fn register_policy(
    tx: &mut Transaction<'_, Postgres>,
    environment: &str,
    policy: Policy<'_>,
) -> sqlx::Result<(i64, StoredPolicy)> {
    sqlx::query(
        "INSERT INTO cq_queue(environment_id,queue_name) VALUES ($1,$2)
            ON CONFLICT (environment_id,queue_name) DO NOTHING",
    )
    .bind(environment)
    .bind(policy.name)
    .execute(&mut **tx)
    .await?;
    let queue: i64 = sqlx::query_scalar(
        "SELECT queue_id FROM cq_queue WHERE environment_id=$1 AND queue_name=$2",
    )
    .bind(environment)
    .bind(policy.name)
    .fetch_one(&mut **tx)
    .await?;
    let [length, tenant, token] = policy.configured;
    sqlx::query(
            "INSERT INTO cq_gate(queue_id,max_waiting,tenant_max,token_max,wait_ms,
                     configured_length,configured_tenant,configured_token,per_server,
                     waiting_target,tenant_target,token_target,enabled)
                     VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$2,$3,$4,true) ON CONFLICT(queue_id) DO NOTHING",
        )
        .bind(queue)
        .bind(policy.waiting)
        .bind(policy.tenant)
        .bind(policy.token)
        .bind(policy.wait_ms)
        .bind(length)
        .bind(tenant)
        .bind(token)
        .bind(policy.per_server)
        .execute(&mut **tx)
        .await?;
    let registered: StoredPolicy = sqlx::query_as(
        "SELECT policy_epoch,wait_ms,configured_length,configured_tenant,
                            configured_token,per_server FROM cq_gate WHERE queue_id=$1",
    )
    .bind(queue)
    .fetch_one(&mut **tx)
    .await?;
    Ok((queue, registered))
}

pub async fn register_owner(
    tx: &mut Transaction<'_, Postgres>,
    owner: Owner,
) -> sqlx::Result<(i32, i32, i32)> {
    sqlx::query(
        "INSERT INTO cq_owner(queue_id,owner,alive_until)
            VALUES ($1,$2,clock_timestamp()+interval '3 seconds')",
    )
    .bind(owner.queue)
    .bind(owner.boot)
    .execute(&mut **tx)
    .await?;
    sqlx::query_as("SELECT waiting,tenant,token FROM cq_resize_v3($1)")
        .bind(owner.queue)
        .fetch_one(&mut **tx)
        .await
}

pub async fn renew_worker(
    pool: &PgPool,
    owner: Owner,
    worker: Uuid,
    large: bool,
) -> sqlx::Result<()> {
    // Keep the ticket high-water mark across links and restarts of Server.
    sqlx::query(
        "WITH renewed AS (
            UPDATE cq_worker SET alive_until=clock_timestamp()+interval '3 seconds',large_capable=$3
             WHERE queue_id=$1 AND worker=$2 AND (large_capable<>$3
                OR alive_until<statement_timestamp()+interval '1500 milliseconds'))
            INSERT INTO cq_worker(queue_id,worker,alive_until,large_capable)
            SELECT $1,$2,clock_timestamp()+interval '3 seconds',$3
            WHERE NOT EXISTS (SELECT FROM cq_worker WHERE queue_id=$1 AND worker=$2)
            ON CONFLICT(queue_id,worker) DO NOTHING",
    )
    .bind(owner.queue)
    .bind(worker)
    .bind(large)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn expired_peers(pool: &PgPool, owner: Owner) -> sqlx::Result<Vec<Uuid>> {
    sqlx::query_scalar(
        "SELECT owner FROM cq_owner WHERE queue_id=$1 AND owner<>$2
                 AND dead_at IS NULL AND alive_until<=clock_timestamp()
                 ORDER BY alive_until LIMIT 16",
    )
    .bind(owner.queue)
    .bind(owner.boot)
    .fetch_all(pool)
    .await
}

pub async fn resize(pool: &PgPool, q: i64) -> sqlx::Result<(i32, i32, i32)> {
    sqlx::query_as("SELECT waiting,tenant,token FROM cq_resize_v3($1)")
        .bind(q)
        .fetch_one(pool)
        .await
}

pub async fn primary(pool: &PgPool, owner: Owner) -> sqlx::Result<(String, DateTime<Utc>)> {
    sqlx::query_as(
        "SELECT coalesce(inet_server_addr()::text,''),pg_postmaster_start_time()
                 FROM cq_owner WHERE queue_id=$1 AND owner=$2 AND dead_at IS NULL
                 AND alive_until>clock_timestamp()",
    )
    .bind(owner.queue)
    .bind(owner.boot)
    .fetch_one(pool)
    .await
}

/// Called only after the registering Server has checked the stored policy.
pub async fn enable_gate(
    tx: &mut Transaction<'_, Postgres>,
    queue: i64,
    epoch: i64,
) -> sqlx::Result<()> {
    sqlx::query(
        "UPDATE cq_gate SET enabled=true WHERE queue_id=$1 AND policy_epoch=$2 AND NOT enabled",
    )
    .bind(queue)
    .bind(epoch)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

// SPDX-License-Identifier: Apache-2.0
//! The runs of runbooks and their steps. `run_leases` decides which Server
//! may write here.

use crate::run_leases::{self, RunLease};
use crate::storage_err;
use munarium_core::{json::LiteralValue, Result};
use serde_json::Value;
use sqlx::{types::Json, PgConnection, PgPool};

type Detail = Option<Json<LiteralValue>>;

/// Create a run with all its steps and take its lease, in one transaction. So
/// no run has an incomplete plan, and none exists that nobody executes.
pub async fn create(
    pool: &PgPool,
    tenant: &str,
    run: &str,
    runbook_ref: &str,
    version_id: Option<&str>,
    steps: &[String],
    owner: &str,
) -> Result<RunLease> {
    let mut tx = pool.begin().await.map_err(storage_err)?;
    sqlx::query(
        "INSERT INTO runbook_runs (tenant_id, id, runbook_ref, state, version_id)
         VALUES ($1, $2, $3, 'running', $4)",
    )
    .bind(tenant)
    .bind(run)
    .bind(runbook_ref)
    .bind(version_id)
    .execute(&mut *tx)
    .await
    .map_err(storage_err)?;
    for (ordinal, name) in steps.iter().enumerate() {
        sqlx::query(
            "INSERT INTO runbook_steps (tenant_id, run_id, ordinal, name, state)
             VALUES ($1, $2, $3, $4, 'pending')",
        )
        .bind(tenant)
        .bind(run)
        .bind(ordinal as i32)
        .bind(name)
        .execute(&mut *tx)
        .await
        .map_err(storage_err)?;
    }
    let lease = run_leases::start(&mut tx, tenant, run, owner).await?;
    tx.commit().await.map_err(storage_err)?;
    Ok(lease)
}

/// A step as its run names it.
#[derive(Clone, Copy)]
pub struct Step<'a> {
    pub ordinal: i32,
    pub name: &'a str,
    /// The lineage that the run writes its events to.
    pub version_id: Option<&'a str>,
}

/// Record the state of a step in the caller's transaction. Without a detail,
/// the earlier one stays. False if the run has no such step.
pub async fn set_step(
    db: &mut PgConnection,
    lease: &RunLease,
    step: Step<'_>,
    state: &str,
    detail: Option<&Value>,
) -> Result<bool> {
    let updated = sqlx::query(
        "UPDATE runbook_steps s SET state = $4, detail = COALESCE($5, s.detail), updated_at = now()
          FROM runbook_runs r
          WHERE s.tenant_id = $1 AND s.run_id = $2 AND s.ordinal = $3 AND s.name = $6
            AND r.tenant_id = s.tenant_id AND r.id = s.run_id
            AND r.version_id IS NOT DISTINCT FROM $7::text",
    )
    .bind(&lease.tenant)
    .bind(&lease.run)
    .bind(step.ordinal)
    .bind(state)
    .bind(detail)
    .bind(step.name)
    .bind(step.version_id)
    .execute(db)
    .await
    .map_err(storage_err)?;
    Ok(updated.rows_affected() == 1)
}

/// Ordinal and state of each step, in order.
pub async fn step_states(pool: &PgPool, tenant: &str, run: &str) -> Result<Vec<(i32, String)>> {
    sqlx::query_as(
        "SELECT ordinal, state FROM runbook_steps
          WHERE tenant_id = $1 AND run_id = $2 ORDER BY ordinal",
    )
    .bind(tenant)
    .bind(run)
    .fetch_all(pool)
    .await
    .map_err(storage_err)
}

/// The detail of the first step with this name.
pub async fn step_detail(
    pool: &PgPool,
    tenant: &str,
    run: &str,
    name: &str,
) -> Result<Option<Value>> {
    let detail: Option<(Detail,)> = sqlx::query_as(
        "SELECT detail FROM runbook_steps
          WHERE tenant_id = $1 AND run_id = $2 AND name = $3 ORDER BY ordinal LIMIT 1",
    )
    .bind(tenant)
    .bind(run)
    .bind(name)
    .fetch_optional(pool)
    .await
    .map_err(storage_err)?;
    Ok(detail.and_then(|(d,)| d).map(|d| d.0 .0))
}

pub struct RecordedStep {
    pub ordinal: i32,
    pub name: String,
    pub state: String,
    pub detail: Option<Value>,
}

/// Every step of a run, in order.
pub async fn steps(pool: &PgPool, tenant: &str, run: &str) -> Result<Vec<RecordedStep>> {
    let rows: Vec<(i32, String, String, Detail)> = sqlx::query_as(
        "SELECT ordinal, name, state, detail FROM runbook_steps
          WHERE tenant_id = $1 AND run_id = $2 ORDER BY ordinal",
    )
    .bind(tenant)
    .bind(run)
    .fetch_all(pool)
    .await
    .map_err(storage_err)?;
    Ok(rows
        .into_iter()
        .map(|(ordinal, name, state, detail)| RecordedStep {
            ordinal,
            name,
            state,
            detail: detail.map(|d| d.0 .0),
        })
        .collect())
}

#[derive(Debug, sqlx::FromRow)]
pub struct Run {
    pub runbook_ref: String,
    pub state: String,
    pub version_id: Option<String>,
}

pub async fn find(pool: &PgPool, tenant: &str, run: &str) -> Result<Option<Run>> {
    sqlx::query_as(
        "SELECT runbook_ref, state, version_id FROM runbook_runs
          WHERE tenant_id = $1 AND id = $2",
    )
    .bind(tenant)
    .bind(run)
    .fetch_optional(pool)
    .await
    .map_err(storage_err)
}

/// The newest runs of a version, or of every version of a name: ID, runbook,
/// state and time of creation.
pub async fn recent(
    pool: &PgPool,
    tenant: &str,
    name_or_ref: &str,
    limit: i64,
) -> Result<Vec<(String, String, String, String)>> {
    sqlx::query_as(
        "SELECT id, runbook_ref, state, created_at::text FROM runbook_runs
          WHERE tenant_id = $1 AND (runbook_ref = $2 OR split_part(runbook_ref, '@', 1) = $2)
          ORDER BY runbook_runs.created_at DESC LIMIT $3",
    )
    .bind(tenant)
    .bind(name_or_ref)
    .bind(limit)
    .fetch_all(pool)
    .await
    .map_err(storage_err)
}

/// The sources of a tenant that hold these bytes. Two paths with the same
/// bytes are two sources.
pub async fn sources_with_content(pool: &PgPool, tenant: &str, hash: &str) -> Result<Vec<String>> {
    sqlx::query_scalar("SELECT source_id FROM sources WHERE tenant_id = $1 AND content_hash = $2")
        .bind(tenant)
        .bind(hash)
        .fetch_all(pool)
        .await
        .map_err(storage_err)
}

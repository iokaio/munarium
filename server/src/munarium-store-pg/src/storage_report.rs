// SPDX-License-Identifier: Apache-2.0
//! What the catalog last recorded about artifacts, builds and retrieval
//! nodes, for the storage page of the console. Operators load that page while
//! something is wrong, so every list takes a limit and no read joins over all
//! artifacts.

use crate::storage_err;
use munarium_core::Result;
use serde::Serialize;
use sqlx::PgPool;

/// One tier's counters, as the catalog last recorded them.
#[derive(Debug, Clone, Default, Serialize, sqlx::FromRow)]
pub struct TierCounts {
    pub artifacts: i64,
    pub bytes: i64,
    pub verified: i64,
    pub sealed: i64,
    pub failed: i64,
    pub retired: i64,
}

pub async fn artifacts(pool: &PgPool, tenant: &str) -> Result<TierCounts> {
    sqlx::query_as(
        "SELECT COUNT(*) AS artifacts,
                -- SUM(bigint) is NUMERIC in PostgreSQL
                COALESCE(SUM(bytes_len), 0)::BIGINT AS bytes,
                COUNT(*) FILTER (WHERE state = 'verified') AS verified,
                COUNT(*) FILTER (WHERE state = 'sealed')   AS sealed,
                COUNT(*) FILTER (WHERE state = 'failed')   AS failed,
                COUNT(*) FILTER (WHERE state = 'retired')  AS retired
           FROM index_artifacts
          WHERE tenant_id = $1",
    )
    .bind(tenant)
    .fetch_one(pool)
    .await
    .map_err(storage_err)
}

pub async fn bindings(pool: &PgPool, tenant: &str) -> Result<i64> {
    sqlx::query_scalar("SELECT COUNT(*) FROM index_artifact_bindings WHERE tenant_id = $1")
        .bind(tenant)
        .fetch_one(pool)
        .await
        .map_err(storage_err)
}

/// Running build attempts: those with a valid lease, and those whose lease
/// ended.
pub async fn attempts(pool: &PgPool, tenant: &str) -> Result<(i64, i64)> {
    sqlx::query_as(
        "SELECT COUNT(*) FILTER (WHERE state = 'running' AND lease_expires_at > now()) AS running,
                COUNT(*) FILTER (WHERE state = 'running' AND lease_expires_at <= now()) AS expired
           FROM index_build_attempts
          WHERE tenant_id = $1",
    )
    .bind(tenant)
    .fetch_one(pool)
    .await
    .map_err(storage_err)
}

/// One selector row: which engine serves a scope.
#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct RolloutRow {
    pub scope_kind: String,
    pub scope_id: String,
    pub serving: String,
    pub prewarm_staged: bool,
    pub required_versions_policy: String,
    pub generation: i64,
}

#[derive(sqlx::FromRow)]
struct CountedScope {
    #[sqlx(flatten)]
    row: RolloutRow,
    datastore_scopes: i64,
}

/// The first scopes, and how many of all scopes the datastore serves.
pub async fn rollout(pool: &PgPool, tenant: &str, limit: i64) -> Result<(Vec<RolloutRow>, i64)> {
    let rows: Vec<CountedScope> = sqlx::query_as(
        "SELECT scope_kind, scope_id, serving, prewarm_staged,
                required_versions_policy, generation,
                count(*) FILTER (WHERE serving = 'datastore') OVER () AS datastore_scopes
           FROM retrieval_rollout
          WHERE tenant_id = $1
          ORDER BY scope_kind, scope_id
          LIMIT $2",
    )
    .bind(tenant)
    .bind(limit)
    .fetch_all(pool)
    .await
    .map_err(storage_err)?;
    let served = rows.first().map_or(0, |r| r.datastore_scopes);
    Ok((rows.into_iter().map(|r| r.row).collect(), served))
}

/// A node's self-report. Soft state: lagging by design, and never
/// authoritative.
///
/// It belongs to an environment and not to a tenant: a process serves every
/// tenant, and the table names none, so that no operator sees the scopes of
/// another tenant.
#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct NodeRow {
    pub node_id: String,
    pub plane: String,
    pub deployment_revision: String,
    pub retrieval_mode: String,
    pub admission_state: String,
    /// How stale, in seconds. The page turns this into fresh / stale /
    /// unknown; a missing row is never rendered as healthy or as absent.
    pub seen_age_secs: i64,
    pub blocking_scopes: i64,
    pub l1_used_bytes: Option<i64>,
    pub l1_budget_bytes: Option<i64>,
    pub l0_used_bytes: Option<i64>,
    pub l0_budget_bytes: Option<i64>,
    pub local_root_health: Option<String>,
}

pub async fn nodes(pool: &PgPool, environment: &str, limit: i64) -> Result<Vec<NodeRow>> {
    sqlx::query_as(
        "SELECT node_id, plane, deployment_revision, retrieval_mode, admission_state,
                EXTRACT(EPOCH FROM (now() - last_seen_at))::BIGINT AS seen_age_secs,
                COALESCE(array_length(blocking_scope_hashes, 1), 0)::BIGINT AS blocking_scopes,
                l1_used_bytes, l1_budget_bytes, l0_used_bytes, l0_budget_bytes,
                local_root_health
           FROM retrieval_node_snapshots
          WHERE environment_id = $1
          ORDER BY plane, node_id
          LIMIT $2",
    )
    .bind(environment)
    .bind(limit)
    .fetch_all(pool)
    .await
    .map_err(storage_err)
}

/// What a plane of an environment should consist of.
#[derive(sqlx::FromRow)]
pub struct Expectation {
    pub plane: String,
    pub deployment_revision: String,
    pub minimum_fresh_nodes: i32,
    pub minimum_open_nodes: i32,
    pub minimum_open_fraction: Option<f64>,
    pub required_mode: String,
    pub generation: i64,
    pub verified_age_secs: Option<i64>,
}

pub async fn expectations(
    pool: &PgPool,
    environment: &str,
    limit: i64,
) -> Result<Vec<Expectation>> {
    sqlx::query_as(
        "SELECT plane, deployment_revision, minimum_fresh_nodes, minimum_open_nodes,
                minimum_open_fraction, required_mode, generation,
                EXTRACT(EPOCH FROM (now() - verified_at))::BIGINT AS verified_age_secs
           FROM retrieval_plane_expectations
          WHERE environment_id = $1
          ORDER BY plane, deployment_revision
          LIMIT $2",
    )
    .bind(environment)
    .bind(limit)
    .fetch_all(pool)
    .await
    .map_err(storage_err)
}

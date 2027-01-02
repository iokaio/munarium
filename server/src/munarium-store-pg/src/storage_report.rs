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

/// The first `limit` of them, or all.
pub async fn expectations(
    pool: &PgPool,
    environment: &str,
    limit: Option<i64>,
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

/// The nodes of one plane of an environment that run one revision and
/// reported in the last `fresh_secs` seconds.
#[derive(Clone, Copy)]
pub struct Fleet<'a> {
    pub environment: &'a str,
    pub plane: &'a str,
    pub revision: &'a str,
    pub fresh_secs: f64,
}

impl Fleet<'_> {
    /// How many of them are ready in this mode.
    pub async fn ready(&self, pool: &PgPool, mode: &str) -> Result<i64> {
        sqlx::query_scalar(
            "SELECT COUNT(*) FROM retrieval_node_snapshots
              WHERE environment_id = $1 AND plane = $2 AND deployment_revision = $3
                AND retrieval_mode = $4 AND admission_state = 'ready'
                AND last_seen_at > now() - make_interval(secs => $5)",
        )
        .bind(self.environment)
        .bind(self.plane)
        .bind(self.revision)
        .bind(mode)
        .bind(self.fresh_secs)
        .fetch_one(pool)
        .await
        .map_err(storage_err)
    }

    /// How many of them have this artifact of an index version open.
    pub async fn with_open(
        &self,
        pool: &PgPool,
        tenant: &str,
        index_version: &str,
        artifact: &str,
    ) -> Result<i64> {
        sqlx::query_scalar(
            "SELECT COUNT(DISTINCT r.node_id)
               FROM index_artifact_residency_snapshots r
               JOIN retrieval_node_snapshots n
                 ON n.environment_id = r.environment_id AND n.node_id = r.node_id
              WHERE r.environment_id = $1 AND r.tenant_id = $2
                AND r.index_version_id = $3 AND r.artifact_id = $4
                AND r.residency_state = 'open'
                AND CASE WHEN n.residency_boot IS NULL OR n.residency_confirmed_at IS DISTINCT FROM n.last_seen_at
                         THEN r.last_seen_at > now() - make_interval(secs => $5)
                         ELSE r.residency_boot = n.residency_boot AND
                              n.residency_confirmed_at > now() - make_interval(secs => $5)
                    END
                AND n.plane = $6 AND n.deployment_revision = $7",
        )
        .bind(self.environment)
        .bind(tenant)
        .bind(index_version)
        .bind(artifact)
        .bind(self.fresh_secs)
        .bind(self.plane)
        .bind(self.revision)
        .fetch_one(pool)
        .await
        .map_err(storage_err)
    }
}

// SPDX-License-Identifier: Apache-2.0
//! Index versions that wait until the search Servers have them open.
//!
//! A version that no search Server holds cannot answer, so it does not become
//! active before. The wait is a row. It makes the search Servers open the
//! version, and the first of them that sees it open everywhere activates it.

use munarium_core::Result;
use sqlx::{PgExecutor, PgPool, Row};

use crate::storage_err;

/// A search Server that has reported lately.
const LIVE: &str = "n.environment_id=$1 AND n.server_role='search'
    AND n.residency_confirmed_at > now()-make_interval(secs=>$2)";

/// What a version needs before it becomes active.
#[derive(Clone, Debug)]
pub struct Gate {
    pub environment: String,
    /// A search Server that has not reported for so many seconds is not live.
    pub stale_after: f64,
    /// How many search Servers this process asks. 0 if it holds the indexes
    /// itself.
    pub listed: u32,
}

/// Search Servers that are live, and those of them that have a version open.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Holders {
    pub live: i64,
    pub open: i64,
}

impl Gate {
    pub async fn holders(
        &self,
        db: impl PgExecutor<'_>,
        tenant: &str,
        version: &str,
        artifact: &str,
    ) -> Result<Holders> {
        let (live, open) = sqlx::query_as(&format!(
            "SELECT count(*), count(r.node_id) FROM retrieval_node_snapshots n
             LEFT JOIN index_artifact_residency_snapshots r
                    ON r.environment_id=n.environment_id AND r.node_id=n.node_id
                   AND r.residency_boot=n.residency_boot AND r.residency_state='open'
                   AND r.tenant_id=$3 AND r.index_version_id=$4 AND r.artifact_id=$5
             WHERE {LIVE}"
        ))
        .bind(&self.environment)
        .bind(self.stale_after)
        .bind(tenant)
        .bind(version)
        .bind(artifact)
        .fetch_one(db)
        .await
        .map_err(storage_err)?;
        Ok(Holders { live, open })
    }

    /// All live search Servers have it, and there is one if this process
    /// needs one. A lost search Server does not stop new versions.
    pub fn admits(&self, holders: Holders) -> bool {
        holders.open == holders.live && (holders.live > 0 || self.listed == 0)
    }

    /// Versions that all live search Servers have open.
    pub async fn ready(&self, pool: &PgPool) -> Result<Vec<Wait>> {
        let rows = sqlx::query(&format!(
            "WITH live AS MATERIALIZED (
                 SELECT n.node_id, n.residency_boot FROM retrieval_node_snapshots n WHERE {LIVE})
             SELECT w.tenant_id, w.scope_kind, w.scope_id, w.index_version_id, w.expected_active,
                    w.listed, (SELECT count(*) FROM live) AS live
               FROM index_version_waits w
               JOIN index_artifact_bindings b ON b.tenant_id=w.tenant_id
                AND b.index_version_id=w.index_version_id AND b.slot='serving'
              WHERE w.environment_id=$1 AND w.activate AND EXISTS (SELECT FROM live)
                AND NOT EXISTS (
                    SELECT FROM live n WHERE NOT EXISTS (
                        SELECT FROM index_artifact_residency_snapshots r
                         WHERE r.environment_id=$1 AND r.node_id=n.node_id
                           AND r.residency_boot=n.residency_boot AND r.residency_state='open'
                           AND r.tenant_id=w.tenant_id AND r.index_version_id=w.index_version_id
                           AND r.artifact_id=b.artifact_id))
              ORDER BY w.requested_at"
        ))
        .bind(&self.environment)
        .bind(self.stale_after)
        .fetch_all(pool)
        .await
        .map_err(storage_err)?;
        Ok(rows
            .into_iter()
            .map(|r| Wait {
                tenant: r.get("tenant_id"),
                scope_kind: r.get("scope_kind"),
                scope_id: r.get("scope_id"),
                version: r.get("index_version_id"),
                expected_active: r.get("expected_active"),
                listed: r.get("listed"),
                live: r.get("live"),
            })
            .collect())
    }

    /// Live search Servers by name.
    pub async fn live(&self, pool: &PgPool) -> Result<Vec<SearchServer>> {
        sqlx::query_as(&format!(
            "SELECT n.node_id, n.zone, n.admission_state='ready' AS ready
               FROM retrieval_node_snapshots n WHERE {LIVE} ORDER BY n.node_id"
        ))
        .bind(&self.environment)
        .bind(self.stale_after)
        .fetch_all(pool)
        .await
        .map_err(storage_err)
    }
}

/// A version that waited and can become active now.
#[derive(Debug)]
pub struct Wait {
    pub tenant: String,
    pub scope_kind: String,
    pub scope_id: String,
    pub version: String,
    pub expected_active: Option<String>,
    pub listed: i32,
    pub live: i64,
}

/// Ends this wait, unless its scope has another one meanwhile.
pub async fn forget(db: impl PgExecutor<'_>, wait: &Wait) -> Result<()> {
    sqlx::query(
        "DELETE FROM index_version_waits WHERE tenant_id=$1 AND scope_kind=$2 AND scope_id=$3
            AND index_version_id=$4 AND expected_active IS NOT DISTINCT FROM $5",
    )
    .bind(&wait.tenant)
    .bind(&wait.scope_kind)
    .bind(&wait.scope_id)
    .bind(&wait.version)
    .bind(&wait.expected_active)
    .execute(db)
    .await
    .map_err(storage_err)?;
    Ok(())
}

#[derive(Debug, sqlx::FromRow)]
pub struct SearchServer {
    pub node_id: String,
    pub zone: Option<String>,
    pub ready: bool,
}

/// A version of one tenant that waits.
#[derive(Debug, sqlx::FromRow)]
pub struct Waiting {
    pub scope_kind: String,
    pub scope_id: String,
    pub index_version_id: String,
    pub activate: bool,
    pub seconds: f64,
}

pub async fn waiting(pool: &PgPool, tenant: &str) -> Result<Vec<Waiting>> {
    sqlx::query_as(
        "SELECT scope_kind, scope_id, index_version_id, activate,
                extract(epoch FROM now()-requested_at)::float8 AS seconds
           FROM index_version_waits WHERE tenant_id=$1 ORDER BY requested_at, scope_id LIMIT 100",
    )
    .bind(tenant)
    .fetch_all(pool)
    .await
    .map_err(storage_err)
}

/// Ends the wait of a scope, in the transaction that changes its version.
pub async fn end(
    db: impl PgExecutor<'_>,
    tenant: &str,
    scope_kind: &str,
    scope_id: &str,
) -> Result<()> {
    sqlx::query(
        "DELETE FROM index_version_waits WHERE tenant_id=$1 AND scope_kind=$2 AND scope_id=$3",
    )
    .bind(tenant)
    .bind(scope_kind)
    .bind(scope_id)
    .execute(db)
    .await
    .map_err(storage_err)?;
    Ok(())
}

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
    /// This process also asks search Servers that hold every index, beside
    /// those of a list that will replace them.
    pub whole: bool,
    /// The lists of groups that this process knows, the newest first. Empty:
    /// every search Server holds every index.
    pub lists: Vec<GroupList>,
}

/// A list that divides the parts of every index over groups of search Servers.
#[derive(Clone, Debug)]
pub struct GroupList {
    pub name: String,
    pub digest: String,
    /// Each group with the number of its search Servers.
    pub groups: Vec<(String, usize)>,
}

impl GroupList {
    /// As in the report of a search Server.
    pub fn id(&self) -> String {
        format!("{}:{}", self.name, self.digest)
    }

    /// Every group has a live search Server that knows this list.
    fn covered(&self, live: &[SearchServer]) -> bool {
        let id = self.id();
        self.groups.iter().all(|(group, _)| {
            live.iter()
                .any(|s| s.group.as_ref() == Some(group) && s.lists.contains(&id))
        })
    }
}

/// Search Servers that are live, and those of them that have a version open.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Holders {
    pub live: i64,
    pub open: i64,
    /// The live ones together have every part.
    pub covered: bool,
}

impl Gate {
    pub async fn holders(
        &self,
        pool: &PgPool,
        tenant: &str,
        version: &str,
        artifact: &str,
    ) -> Result<Holders> {
        let covered = self.covered(&self.live(pool).await?);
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
        .fetch_one(pool)
        .await
        .map_err(storage_err)?;
        Ok(Holders {
            live,
            open,
            covered,
        })
    }

    /// While a list replaces another one, the parts of one of them are enough,
    /// and so is a search Server with every index that the list replaces.
    fn covered(&self, live: &[SearchServer]) -> bool {
        self.lists.is_empty()
            || self.lists.iter().any(|list| list.covered(live))
            || self.whole && live.iter().any(|s| s.group.is_none())
    }

    /// All live search Servers have it, and there is one if this process
    /// needs one. A lost search Server does not stop new versions.
    pub fn admits(&self, holders: Holders) -> bool {
        holders.open == holders.live && holders.covered && (holders.live > 0 || self.listed == 0)
    }

    /// Versions that all live search Servers have open.
    pub async fn ready(&self, pool: &PgPool) -> Result<Vec<Ready>> {
        if !self.covered(&self.live(pool).await?) {
            return Ok(Vec::new());
        }
        let rows = sqlx::query(&format!(
            "WITH live AS MATERIALIZED (
                 SELECT n.node_id, n.residency_boot FROM retrieval_node_snapshots n WHERE {LIVE})
             SELECT w.tenant_id, w.scope_kind, w.scope_id, w.index_version_id, w.expected_active,
                    w.listed, (SELECT count(*) FROM live) AS live
               FROM index_version_waits w
               JOIN index_artifact_bindings b ON b.tenant_id=w.tenant_id
                AND b.index_version_id=w.index_version_id AND b.slot='serving'
              WHERE w.environment_id=$1 AND w.activate AND w.ended_because IS NULL
                AND EXISTS (SELECT FROM live)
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
            .map(|r| Ready {
                listed: r.get("listed"),
                live: r.get("live"),
                wait: Wait {
                    tenant: r.get("tenant_id"),
                    scope_kind: r.get("scope_kind"),
                    scope_id: r.get("scope_id"),
                    version: r.get("index_version_id"),
                    expected_active: r.get("expected_active"),
                },
            })
            .collect())
    }

    /// Every version of this environment that shall become active.
    pub async fn waits(&self, pool: &PgPool) -> Result<Vec<Wait>> {
        sqlx::query_as(
            "SELECT tenant_id AS tenant, scope_kind, scope_id, index_version_id AS version,
                    expected_active
               FROM index_version_waits
              WHERE environment_id=$1 AND activate AND ended_because IS NULL",
        )
        .bind(&self.environment)
        .fetch_all(pool)
        .await
        .map_err(storage_err)
    }

    /// Live search Servers by name.
    pub async fn live(&self, pool: &PgPool) -> Result<Vec<SearchServer>> {
        sqlx::query_as(&format!(
            "SELECT n.node_id, n.zone, n.admission_state='ready' AS ready,
                    n.search_group AS \"group\", n.search_lists AS lists,
                    coalesce(n.l1_used_bytes,0) AS bytes, n.l1_largest_bytes AS largest,
                    n.l1_free_bytes AS free
               FROM retrieval_node_snapshots n WHERE {LIVE} ORDER BY n.node_id"
        ))
        .bind(&self.environment)
        .bind(self.stale_after)
        .fetch_all(pool)
        .await
        .map_err(storage_err)
    }
}

/// A version that shall become active.
#[derive(Debug, sqlx::FromRow)]
pub struct Wait {
    pub tenant: String,
    pub scope_kind: String,
    pub scope_id: String,
    pub version: String,
    pub expected_active: Option<String>,
}

/// One that can become active now.
#[derive(Debug)]
pub struct Ready {
    pub wait: Wait,
    pub listed: i32,
    pub live: i64,
}

/// Ends this wait with a reason that the report shows, unless its scope has
/// another one meanwhile.
pub async fn give_up(pool: &PgPool, wait: &Wait, because: &str) -> Result<()> {
    sqlx::query(
        "UPDATE index_version_waits SET ended_because=$6
          WHERE tenant_id=$1 AND scope_kind=$2 AND scope_id=$3 AND index_version_id=$4
            AND expected_active IS NOT DISTINCT FROM $5 AND ended_because IS NULL",
    )
    .bind(&wait.tenant)
    .bind(&wait.scope_kind)
    .bind(&wait.scope_id)
    .bind(&wait.version)
    .bind(&wait.expected_active)
    .bind(because)
    .execute(pool)
    .await
    .map_err(storage_err)?;
    Ok(())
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
    /// `None`: it holds every index.
    pub group: Option<String>,
    /// As [`GroupList::id`].
    pub lists: Vec<String>,
    /// On its disk: all artifacts, the largest one, and the space that is left.
    pub bytes: i64,
    pub largest: Option<i64>,
    pub free: Option<i64>,
}

/// A version of one tenant that waits.
#[derive(Debug, sqlx::FromRow)]
pub struct Waiting {
    pub scope_kind: String,
    pub scope_id: String,
    pub index_version_id: String,
    pub activate: bool,
    /// The version can no longer become active.
    pub ended_because: Option<String>,
    pub seconds: f64,
}

pub async fn waiting(pool: &PgPool, tenant: &str) -> Result<Vec<Waiting>> {
    sqlx::query_as(
        "SELECT scope_kind, scope_id, index_version_id, activate, ended_because,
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

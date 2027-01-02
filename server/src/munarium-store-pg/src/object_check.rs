// SPDX-License-Identifier: Apache-2.0
//! The rows that name an object outside the ledger, for the operator's check
//! after a restore. It covers every tenant of the installation.
//!
//! Each page is a short statement of its own. No transaction stays open
//! between two pages, so a check of millions of rows holds back no cleanup
//! of a serving database. It takes no lock that a writer waits for.

use crate::storage_err;
use munarium_core::Result;
use sqlx::{postgres::PgPoolOptions, PgPool};
use std::collections::HashSet;
use uuid::Uuid;

/// In the order of the check.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "kebab-case")]
pub enum Kind {
    Original,
    Evidence,
    SearchArtifact,
}

impl Kind {
    pub const ALL: [Self; 3] = [Self::Original, Self::Evidence, Self::SearchArtifact];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Original => "original",
            Self::Evidence => "evidence",
            Self::SearchArtifact => "search-artifact",
        }
    }
}

/// The primary key of a row. `part` is the artifact ID of a search artifact,
/// whose `id` is its index version. The other kinds leave it empty.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RowKey {
    pub tenant: String,
    pub id: String,
    pub part: String,
}

/// The row records that Server has removed the bytes.
pub const ERASED: &str = "erased";

#[derive(Debug, Clone, PartialEq, sqlx::FromRow)]
pub struct NamedObject {
    pub tenant: String,
    pub id: String,
    pub part: String,
    /// The name in the store, without the tenant. For a search artifact the
    /// prefix of its components.
    pub path: String,
    pub sha256: String,
    pub bytes_len: i64,
    /// The store that the row records. Only originals record one.
    pub backend: Option<String>,
    /// Why the object may be absent by right. It can still be there. After
    /// [`ERASED`] it must not be.
    pub released: Option<String>,
    /// Registered for an upload that may never have arrived.
    pub awaited: bool,
    pub manifest: Option<serde_json::Value>,
}

impl NamedObject {
    pub fn key(&self) -> RowKey {
        RowKey {
            tenant: self.tenant.clone(),
            id: self.id.clone(),
            part: self.part.clone(),
        }
    }
}

/// Every connection refuses writes, so the command can also read a standby.
pub async fn connect(url: &str, connections: u32) -> Result<PgPool> {
    PgPoolOptions::new()
        .max_connections(connections)
        .after_connect(|conn, _| {
            Box::pin(async move {
                crate::session::limit_connection(conn).await?;
                sqlx::query("SET default_transaction_read_only = on")
                    .execute(conn)
                    .await?;
                Ok(())
            })
        })
        .connect(url)
        .await
        .map_err(storage_err)
}

pub async fn installation(pool: &PgPool) -> Result<Uuid> {
    sqlx::query_scalar("SELECT installation_id FROM server_installation")
        .fetch_one(pool)
        .await
        .map_err(storage_err)
}

/// Up to `rows` rows behind `after`, in the order of the primary key.
pub async fn page(
    pool: &PgPool,
    kind: Kind,
    after: &RowKey,
    rows: i64,
) -> Result<Vec<NamedObject>> {
    read(pool, kind, ">", after, rows).await
}

/// The same row as it is now. `None` if it has been deleted.
pub async fn again(pool: &PgPool, kind: Kind, key: &RowKey) -> Result<Option<NamedObject>> {
    let row = read(pool, kind, "=", key, 1).await?;
    Ok(row.into_iter().next())
}

/// Those of these names, each a tenant and a path, that a row whose bytes are
/// not erased gives to its object. No index leads to the evidence of a path,
/// so ask once for many.
pub async fn still_named(
    pool: &PgPool,
    kind: Kind,
    tenants: &[String],
    paths: &[String],
) -> Result<HashSet<(String, String)>> {
    let sql = match kind {
        Kind::Original => {
            "SELECT s.tenant_id, s.filename
               FROM unnest($1::text[], $2::text[]) AS o(tenant, path)
               JOIN sources s ON s.tenant_id = o.tenant AND s.filename = o.path
               LEFT JOIN source_retention r
                 ON r.tenant_id = s.tenant_id AND r.source_id = s.source_id
              WHERE r.cleanup_state IS DISTINCT FROM 'completed'"
        }
        Kind::Evidence => {
            "SELECT e.tenant_id, e.blob_path
               FROM unnest($1::text[], $2::text[]) AS o(tenant, path)
               JOIN evidence_artifacts e ON e.tenant_id = o.tenant AND e.blob_path = o.path
              WHERE e.state <> 'purged' AND e.purged_at IS NULL"
        }
        Kind::SearchArtifact => return Ok(HashSet::new()),
    };
    let named = sqlx::query_as(sql).bind(tenants).bind(paths);
    let named: Vec<(String, String)> = named.fetch_all(pool).await.map_err(storage_err)?;
    Ok(named.into_iter().collect())
}

async fn read(
    pool: &PgPool,
    kind: Kind,
    than: &str,
    key: &RowKey,
    rows: i64,
) -> Result<Vec<NamedObject>> {
    let sql = match kind {
        // A hold keeps the object of a denied source.
        Kind::Original => format!(
            "SELECT s.tenant_id AS tenant, s.source_id AS id, ''::text AS part,
                    s.filename AS path, s.content_hash AS sha256, s.bytes_len,
                    s.storage_backend AS backend,
                    CASE WHEN r.cleanup_state = 'completed' THEN 'erased'
                         WHEN r.denied AND NOT r.hold THEN 'denied' END AS released,
                    false AS awaited, NULL::jsonb AS manifest
               FROM sources s
               LEFT JOIN source_retention r
                 ON r.tenant_id = s.tenant_id AND r.source_id = s.source_id
              WHERE (s.tenant_id, s.source_id) {than} ($1, $2)
              ORDER BY s.tenant_id, s.source_id LIMIT {rows}"
        ),
        // The bytes arrive before the grant of an upload is spent.
        Kind::Evidence => format!(
            "SELECT e.tenant_id AS tenant, e.evidence_id AS id, ''::text AS part,
                    e.blob_path AS path, regexp_replace(e.artifact_hash, '^sha256:', '') AS sha256,
                    e.bytes_len, NULL::text AS backend,
                    CASE WHEN e.state = 'purged' OR e.purged_at IS NOT NULL THEN 'erased'
                         WHEN NOT e.legal_hold AND e.expires_at <= statement_timestamp()
                         THEN 'expired' END AS released,
                    e.state = 'pending' AND NOT e.legal_hold AND NOT EXISTS (
                        SELECT FROM evidence_grants g
                         WHERE g.tenant_id = e.tenant_id AND g.evidence_id = e.evidence_id
                           AND g.used_at IS NOT NULL) AS awaited,
                    NULL::jsonb AS manifest
               FROM evidence_artifacts e
              WHERE (e.tenant_id, e.evidence_id) {than} ($1, $2)
              ORDER BY e.tenant_id, e.evidence_id LIMIT {rows}"
        ),
        Kind::SearchArtifact => format!(
            "SELECT tenant_id AS tenant, index_version_id AS id, artifact_id AS part,
                    artifact_uri AS path, artifact_id AS sha256, bytes_len,
                    NULL::text AS backend,
                    CASE WHEN state IN ('retired', 'failed') THEN state END AS released,
                    false AS awaited, artifact_manifest AS manifest
               FROM index_artifacts
              WHERE (tenant_id, index_version_id, artifact_id) {than} ($1, $2, $3)
              ORDER BY tenant_id, index_version_id, artifact_id LIMIT {rows}"
        ),
    };
    let mut query = sqlx::query_as(&sql).bind(&key.tenant).bind(&key.id);
    if kind == Kind::SearchArtifact {
        query = query.bind(&key.part);
    }
    query.fetch_all(pool).await.map_err(storage_err)
}

// SPDX-License-Identifier: Apache-2.0
//! The collections of a tenant and the index versions built for them, as far
//! as the console and the checks of an answer need them.

use crate::storage_err;
use munarium_core::Result;
use serde_json::Value;
use sqlx::PgPool;

/// One built index version. The manifest stays after `retireOld` removed the
/// chunks, so a retired version is still in the list.
#[derive(sqlx::FromRow)]
pub struct IndexVersion {
    pub id: String,
    pub active: bool,
    pub watermark_seq: i64,
    pub built_at: String,
    pub manifest: Value,
}

/// The newest versions of a collection, or only `version`.
pub async fn index_versions(
    pool: &PgPool,
    tenant: &str,
    collection: &str,
    version: Option<&str>,
    limit: i64,
) -> Result<Vec<IndexVersion>> {
    sqlx::query_as(
        "SELECT id, active, watermark_seq, built_at::text, manifest FROM index_versions
          WHERE tenant_id = $1 AND collection_id = $2 AND ($3::text IS NULL OR id = $3)
          ORDER BY index_versions.built_at DESC LIMIT $4",
    )
    .bind(tenant)
    .bind(collection)
    .bind(version)
    .bind(limit)
    .fetch_all(pool)
    .await
    .map_err(storage_err)
}

/// How many documents have passages in an index version, in PostgreSQL or only
/// in the parts of its index.
pub async fn indexed_documents(
    pool: &PgPool,
    tenant: &str,
    collection: &str,
    version: &str,
) -> Result<i64> {
    sqlx::query_scalar(
        "SELECT CASE WHEN EXISTS (SELECT FROM index_passage_places p
                                WHERE p.tenant_id = $1 AND p.index_version_id = $3)
         THEN (SELECT count(*) FROM index_versions i
                 JOIN index_filter_sources f ON f.tenant_id = $1 AND f.index_version_id = $3
                WHERE i.tenant_id = $1 AND i.id = $3 AND i.collection_id = $2 AND f.passages > 0)
         ELSE (SELECT count(DISTINCT c.source_id) FROM collection_chunks c
          WHERE c.tenant_id = $1 AND c.collection_id = $2
            AND c.index_version_id = ANY(ARRAY[$3, (SELECT passage_base($1, $3))])
            AND NOT EXISTS (
                SELECT FROM index_version_replaced r
                 WHERE r.tenant_id = $1 AND r.index_version_id = $3 AND r.source_id = c.source_id
                   AND c.index_version_id <> $3)) END",
    )
    .persistent(crate::session::named())
    .bind(tenant)
    .bind(collection)
    .bind(version)
    .fetch_one(pool)
    .await
    .map_err(storage_err)
}

/// Access level and compartments of each active collection with one of these
/// names. A name without an active collection has no row.
pub async fn access(
    pool: &PgPool,
    tenant: &str,
    names: &[&str],
) -> Result<Vec<(i32, Vec<String>)>> {
    sqlx::query_as(
        "SELECT access_level, compartments FROM collections
         WHERE tenant_id=$1 AND status='active' AND name=ANY($2)",
    )
    .bind(tenant)
    .bind(names)
    .fetch_all(pool)
    .await
    .map_err(storage_err)
}

/// ID, name, access level and compartments of each active collection with one
/// of these names.
pub async fn named(
    pool: &PgPool,
    tenant: &str,
    names: &[String],
) -> Result<Vec<(String, String, i32, Vec<String>)>> {
    sqlx::query_as(
        "SELECT id,name,access_level,compartments FROM collections
         WHERE tenant_id=$1 AND name=ANY($2) AND status='active'",
    )
    .bind(tenant)
    .bind(names)
    .fetch_all(pool)
    .await
    .map_err(storage_err)
}

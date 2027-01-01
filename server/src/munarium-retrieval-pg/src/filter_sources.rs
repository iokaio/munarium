// SPDX-License-Identifier: Apache-2.0
//! Immutable source metadata for a logical collection version.
use crate::{storage_err, PgRetrieval};
use munarium_core::{KernelError, Result};
use sha2::Digest as _;
use sqlx::{Postgres, Transaction};

/// A restriction resolved against an authorized, pinned collection version.
pub struct SourceFilter(pub(crate) serde_json::Value);

impl PgRetrieval {
    /// Claim the entire snapshot in one statement. If another build won the
    /// row lock PostgreSQL rechecks the NULL guard. Read the winner with a
    /// fresh statement snapshot before deciding whether this build converged.
    pub(crate) async fn record_filter_sources(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        collection: &str,
        version: &str,
        sources: &[[&str; 4]],
    ) -> Result<bool> {
        let payload =
            serde_json::to_string(sources).map_err(|e| KernelError::Storage(e.to_string()))?;
        let digest = hex::encode(sha2::Sha256::digest(payload.as_bytes()));
        let claimed: bool = sqlx::query_scalar(
            "WITH claimed AS (
                UPDATE index_versions SET filter_sources_sha256=$4
                 WHERE tenant_id=$1 AND collection_id=$2 AND id=$3
                   AND filter_sources_sha256 IS NULL
                 RETURNING tenant_id, id
             ), captured AS (
                INSERT INTO index_filter_sources
                    (tenant_id, index_version_id, source_id, source_path, media_type, source_hash)
                SELECT tenant_id, id, item->>0, item->>1, item->>2, item->>3
                  FROM claimed, jsonb_array_elements($5::jsonb) item
             )
             SELECT EXISTS (SELECT FROM claimed)",
        )
        .bind(&self.tenant_id)
        .bind(collection)
        .bind(version)
        .bind(&digest)
        .bind(payload)
        .fetch_one(&mut **tx)
        .await
        .map_err(storage_err)?;
        if claimed {
            return Ok(true);
        }
        sqlx::query_scalar(
            "SELECT filter_sources_sha256=$4 FROM index_versions
             WHERE tenant_id=$1 AND collection_id=$2 AND id=$3",
        )
        .bind(&self.tenant_id)
        .bind(collection)
        .bind(version)
        .bind(digest)
        .fetch_one(&mut **tx)
        .await
        .map_err(storage_err)
    }

    /// Older versions can supply paths from immutable chunk provenance only.
    /// A read never fills in missing metadata from today's source catalog.
    pub async fn source_filter(
        &self,
        collection: &str,
        version: &str,
        prefixes: &[String],
        media: &[String],
        publication: Option<(&str, &str)>,
    ) -> Result<SourceFilter> {
        let legacy: bool = sqlx::query_scalar(
            "SELECT filter_sources_sha256 IS NULL FROM index_versions
             WHERE tenant_id=$1 AND collection_id=$2 AND id=$3",
        )
        .bind(&self.tenant_id)
        .bind(collection)
        .bind(version)
        .fetch_one(&self.pool)
        .await
        .map_err(storage_err)?;
        if legacy && !media.is_empty() {
            return Err(KernelError::InvalidInput(format!(
                "index {version} lacks immutable media type metadata"
            )));
        }
        if legacy && !prefixes.is_empty() {
            let has_path: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT FROM collection_chunks c JOIN chunk_provenance p
                 USING (tenant_id, index_version_id, chunk_id)
                 WHERE c.tenant_id=$1 AND c.collection_id=$2 AND c.index_version_id=$3
                   AND p.source_path IS NOT NULL)",
            )
            .persistent(false)
            .bind(&self.tenant_id)
            .bind(collection)
            .bind(version)
            .fetch_one(&self.pool)
            .await
            .map_err(storage_err)?;
            if !has_path {
                return Err(KernelError::InvalidInput(format!(
                    "index {version} lacks immutable source path metadata"
                )));
            }
        }
        Ok(SourceFilter(serde_json::json!({
            "legacy": legacy, "prefixes": prefixes, "media": media,
            "source": publication.map(|p| p.0), "digest": publication.map(|p| p.1),
        })))
    }

    /// Only datastore needs an ID list outside PostgreSQL. PostgreSQL's own
    /// candidate queries apply the same function before their respective cuts.
    pub async fn matching_sources(
        &self,
        collection: &str,
        version: &str,
        filter: &SourceFilter,
    ) -> Result<Vec<String>> {
        sqlx::query_scalar("SELECT matching_index_sources($1,$2,$3,$4)")
            .bind(&self.tenant_id)
            .bind(collection)
            .bind(version)
            .bind(&filter.0)
            .fetch_all(&self.pool)
            .await
            .map_err(storage_err)
    }
}

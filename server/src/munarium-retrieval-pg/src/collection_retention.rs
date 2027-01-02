// SPDX-License-Identifier: Apache-2.0
//! Build selection and immutable retention exclusions for collections.
use munarium_core::Result;
use munarium_store_pg::source_retention;
use sqlx::{postgres::PgRow, Postgres, Row, Transaction};
use std::collections::BTreeMap;

use crate::{storage_err, PgRetrieval};

/// Tenant-local source retention record ID mapped to the denied logical path.
pub type RetentionExclusions = BTreeMap<String, String>;

impl PgRetrieval {
    /// Expand literal path/media selectors in a single transaction. Origin is
    /// recorded even for a denied path that cannot acquire a new binding.
    pub async fn bind_matching_sources(
        &self,
        collection: &str,
        prefix: Option<&str>,
        media_types: &[String],
    ) -> Result<()> {
        if prefix.is_none() && media_types.is_empty() {
            return Ok(());
        }
        let mut tx = self.pool().begin().await.map_err(storage_err)?;
        sqlx::query(
            "INSERT INTO collection_source_binding_origins
                (tenant_id, collection_id, source_id, explicit)
             SELECT $1, $2, source_id, false FROM (
                 SELECT source_id FROM sources
                  WHERE tenant_id=$1 AND ($3::text IS NULL OR starts_with(filename, $3))
                    AND (cardinality($4::text[])=0 OR media_type=ANY($4))
                 UNION
                 SELECT source_id FROM source_retention
                  WHERE tenant_id=$1 AND denied AND starts_with(path, $3)
                    AND cardinality($4)=0
             ) matched
             ORDER BY source_id
             ON CONFLICT DO NOTHING",
        )
        .bind(&self.tenant_id)
        .bind(collection)
        .bind(prefix)
        .bind(media_types)
        .execute(&mut *tx)
        .await
        .map_err(storage_err)?;
        sqlx::query(
            "INSERT INTO collection_sources (tenant_id, collection_id, source_id)
             SELECT s.tenant_id, $2, s.source_id FROM sources s
              WHERE s.tenant_id=$1 AND ($3::text IS NULL OR starts_with(s.filename, $3))
                AND (cardinality($4::text[])=0 OR s.media_type=ANY($4))
                AND NOT EXISTS (SELECT 1 FROM source_retention r
                                 WHERE r.tenant_id=$1 AND r.source_id=s.source_id AND r.denied)
                AND NOT EXISTS (SELECT 1 FROM collection_sources c
                                 WHERE c.tenant_id=$1 AND c.collection_id=$2 AND c.source_id=s.source_id)
              ORDER BY s.source_id
             ON CONFLICT DO NOTHING",
        )
        .bind(&self.tenant_id)
        .bind(collection)
        .bind(prefix)
        .bind(media_types)
        .execute(&mut *tx)
        .await
        .map_err(storage_err)?;
        tx.commit().await.map_err(storage_err)
    }

    pub(crate) async fn collection_build_sources(
        &self,
        collection: &str,
    ) -> Result<(Vec<PgRow>, RetentionExclusions)> {
        // One snapshot for the permitted rows and the exclusion receipts.
        let rows = sqlx::query(
            "WITH candidates AS (
                SELECT source_id FROM collection_sources WHERE tenant_id=$1 AND collection_id=$2
                UNION
                SELECT o.source_id FROM collection_source_binding_origins o
                 JOIN source_retention r USING (tenant_id, source_id)
                 WHERE o.tenant_id=$1 AND o.collection_id=$2 AND NOT o.explicit AND r.denied
             )
             SELECT c.source_id, s.filename, s.content_hash, s.media_type, s.bytes_len,
                    to_char(s.document_date, 'YYYY-MM-DD') AS document_date,
                    r.path AS denied_path, COALESCE(o.explicit, true) AS explicit
               FROM candidates c
               LEFT JOIN sources s ON s.tenant_id=$1 AND s.source_id=c.source_id
               LEFT JOIN source_retention r ON r.tenant_id=$1 AND r.source_id=c.source_id AND r.denied
               LEFT JOIN collection_source_binding_origins o
                 ON o.tenant_id=$1 AND o.collection_id=$2 AND o.source_id=c.source_id
              ORDER BY c.source_id",
        )
        .bind(&self.tenant_id)
        .bind(collection)
        .fetch_all(self.pool())
        .await
        .map_err(storage_err)?;
        let mut exclusions = RetentionExclusions::new();
        let mut permitted = Vec::new();
        for row in rows {
            if let Some(path) = row.get::<Option<String>, _>("denied_path") {
                if row.get::<bool, _>("explicit") {
                    self.observe_cache(
                        crate::index_build_metrics::ExtractionCacheReason::BlockedRetention,
                    );
                    return Err(source_retention::denied());
                }
                exclusions.insert(row.get("source_id"), path);
            } else if row.get::<Option<&str>, _>("filename").is_some() {
                permitted.push(row);
            }
        }
        Ok((permitted, exclusions))
    }

    pub async fn assert_collection_version_readable(
        &self,
        collection: &str,
        version: &str,
    ) -> Result<()> {
        source_retention::assert_collection_version(
            &mut *self.reader().await?,
            &self.tenant_id,
            collection,
            version,
        )
        .await
    }

    pub(crate) async fn assert_build_retention(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        collection: &str,
        exclusions: &RetentionExclusions,
    ) -> Result<()> {
        // No denial can commit between this check and the commit of the build.
        source_retention::hold_denials(tx, &self.tenant_id).await?;
        let denied: bool = sqlx::query_scalar("SELECT collection_retention_denied($1, $2, $3)")
            .bind(&self.tenant_id)
            .bind(collection)
            .bind(sqlx::types::Json(exclusions))
            .fetch_one(&mut **tx)
            .await
            .map_err(storage_err)?;
        if denied {
            self.observe_cache(crate::index_build_metrics::ExtractionCacheReason::BlockedRetention);
            return Err(source_retention::denied());
        }
        Ok(())
    }

    /// The active pointer and the vocabulary fence commit together. A worker
    /// holding the previous vocabulary generation loses its compare-and-swap.
    pub(crate) async fn prepare_collection_activation(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        collection: &str,
        index: &str,
    ) -> Result<()> {
        source_retention::assert_collection_version(&mut **tx, &self.tenant_id, collection, index)
            .await?;
        munarium_store_pg::index_removals::refuse_retired(
            tx,
            &self.tenant_id,
            "collection",
            collection,
            index,
        )
        .await?;
        munarium_store_pg::rollout::hold_for_passages(&mut *tx, &self.tenant_id, collection, index)
            .await?;
        sqlx::query(
            "UPDATE collection_vocabularies
                SET vocabulary = vocabulary || '{\"groups\":[],\"sampled_sources\":[],\"corpus_fingerprint\":\"\",\"origin\":\"none\",\"status\":\"pending\"}',
                    revision=revision+1, lease_id=NULL, lease_until=NULL, attempted_at=NULL
              WHERE tenant_id=$1 AND collection_id=$2
                AND EXISTS (
                    SELECT 1 FROM index_versions next
                    WHERE next.tenant_id=$1 AND next.collection_id=$2 AND next.id=$3
                      AND next.manifest ? 'retention_exclusions'
                      AND next.manifest->'retention_exclusions' IS DISTINCT FROM (
                          SELECT prior.manifest->'retention_exclusions' FROM index_versions prior
                           WHERE prior.tenant_id=$1 AND prior.collection_id=$2 AND prior.active
                      )
                )",
        )
        .bind(&self.tenant_id)
        .bind(collection)
        .bind(index)
        .execute(&mut **tx)
        .await
        .map_err(storage_err)?;
        munarium_store_pg::search_servers::end(&mut **tx, &self.tenant_id, "collection", collection)
            .await
    }

    pub async fn lock_collection_activation(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        collection: &str,
    ) -> Result<()> {
        sqlx::query("SELECT pg_advisory_xact_lock(hashtext($1 || ':activate:' || $2))")
            .bind(&self.tenant_id)
            .bind(collection)
            .execute(&mut **tx)
            .await
            .map_err(storage_err)?;
        Ok(())
    }
}

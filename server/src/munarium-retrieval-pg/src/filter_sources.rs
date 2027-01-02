// SPDX-License-Identifier: Apache-2.0
//! Immutable source metadata for a logical collection version.
use crate::{storage_err, PgRetrieval};
use munarium_core::{KernelError, Result};
use sha2::Digest as _;
use sqlx::{Postgres, Transaction};

/// An inclusive range of stated document dates. Either end may be open. The
/// caller has checked that each bound is a calendar date.
#[derive(Clone, Default, Debug, PartialEq, Eq)]
pub struct DocumentDates {
    pub from: Option<String>,
    pub to: Option<String>,
}

/// What a version keeps about one source. A date is a fifth member only when
/// one was stated, so a version without dates keeps the digest it always had.
pub(crate) fn filter_source<'a>(
    source_id: &'a str,
    path: &'a str,
    media_type: &'a str,
    hash: &'a str,
    document_date: Option<&'a str>,
) -> Vec<&'a str> {
    let mut source = vec![source_id, path, media_type, hash];
    source.extend(document_date);
    source
}

/// A restriction resolved against an authorized, pinned collection version.
pub struct SourceFilter(pub(crate) serde_json::Value);

/// The condition that keeps a search to the passages `c` of the filtered
/// sources, with the filter as parameter `number`, and nothing without a
/// filter, so that such a search does not depend on the function at all.
pub(crate) fn only_sources(filter: Option<&SourceFilter>, number: u8) -> String {
    match filter {
        // The test for NULL is never true here. It keeps the planner from
        // turning the condition into a join, which makes the vector search
        // slower and keeps it on one processor.
        Some(_) => format!(
            "AND (${number}::jsonb IS NULL
                  OR c.source_id IN (SELECT matching_index_sources($1,$2,$3,${number})))"
        ),
        None => String::new(),
    }
}

impl SourceFilter {
    /// The values of one list of the restriction: `prefixes` or `media`.
    pub fn list(&self, member: &str) -> Vec<String> {
        let values = self.0[member].as_array().into_iter().flatten();
        values
            .filter_map(|v| v.as_str().map(str::to_owned))
            .collect()
    }

    /// One value: `source`, `digest`, `date_from` or `date_to`.
    pub fn value(&self, member: &str) -> Option<String> {
        self.0[member].as_str().map(str::to_owned)
    }
}

/// What a version recorded about one of its sources.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct FilterSource {
    pub source_id: String,
    pub source_path: String,
    pub media_type: String,
    pub source_hash: String,
    /// `YYYY-MM-DD`
    pub document_date: Option<String>,
}

impl PgRetrieval {
    /// The sources that filters of this version select from, or `None` for a
    /// version that recorded none.
    pub async fn recorded_filter_sources(
        &self,
        version: &str,
    ) -> Result<Option<Vec<FilterSource>>> {
        let recorded: Option<bool> = sqlx::query_scalar(
            "SELECT filter_sources_sha256 IS NOT NULL FROM index_versions
             WHERE tenant_id=$1 AND id=$2",
        )
        .bind(&self.tenant_id)
        .bind(version)
        .fetch_optional(&self.pool)
        .await
        .map_err(storage_err)?;
        if recorded != Some(true) {
            return Ok(None);
        }
        sqlx::query_as(
            "SELECT source_id, source_path, media_type, source_hash,
                    to_char(document_date, 'YYYY-MM-DD') AS document_date
               FROM index_filter_sources WHERE tenant_id=$1 AND index_version_id=$2",
        )
        .bind(&self.tenant_id)
        .bind(version)
        .fetch_all(&self.pool)
        .await
        .map(Some)
        .map_err(storage_err)
    }

    /// Claim the entire snapshot in one statement. If another build won the
    /// row lock PostgreSQL rechecks the NULL guard. Read the winner with a
    /// fresh statement snapshot before deciding whether this build converged.
    pub(crate) async fn record_filter_sources(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        collection: &str,
        version: &str,
        sources: &[Vec<&str>],
    ) -> Result<bool> {
        let payload =
            serde_json::to_string(sources).map_err(|e| KernelError::Storage(e.to_string()))?;
        let digest = hex::encode(sha2::Sha256::digest(payload.as_bytes()));
        let claimed: bool = sqlx::query_scalar(
            "WITH claimed AS (
                UPDATE index_versions
                   SET filter_sources_sha256=$4, filter_dates_recorded=true
                 WHERE tenant_id=$1 AND collection_id=$2 AND id=$3
                   AND filter_sources_sha256 IS NULL
                 RETURNING tenant_id, id
             ), captured AS (
                INSERT INTO index_filter_sources
                    (tenant_id, index_version_id, source_id, source_path, media_type, source_hash,
                     document_date)
                SELECT tenant_id, id, item->>0, item->>1, item->>2, item->>3, (item->>4)::date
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
        // An equal digest proves that no source of this build has a date that
        // the version lacks. An older version can then answer date ranges.
        sqlx::query(
            "UPDATE index_versions SET filter_dates_recorded=true
             WHERE tenant_id=$1 AND collection_id=$2 AND id=$3
               AND filter_sources_sha256=$4 AND NOT filter_dates_recorded",
        )
        .bind(&self.tenant_id)
        .bind(collection)
        .bind(version)
        .bind(&digest)
        .execute(&mut **tx)
        .await
        .map_err(storage_err)?;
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
        dates: Option<&DocumentDates>,
    ) -> Result<SourceFilter> {
        let (legacy, dated): (bool, bool) = sqlx::query_as(
            "SELECT filter_sources_sha256 IS NULL, filter_dates_recorded FROM index_versions
             WHERE tenant_id=$1 AND collection_id=$2 AND id=$3",
        )
        .bind(&self.tenant_id)
        .bind(collection)
        .bind(version)
        .fetch_one(&mut *self.reader().await?)
        .await
        .map_err(storage_err)?;
        if legacy && !media.is_empty() {
            return Err(KernelError::InvalidInput(format!(
                "index {version} lacks immutable media type metadata"
            )));
        }
        if (legacy || !dated) && dates.is_some() {
            return Err(KernelError::InvalidInput(format!(
                "index {version} lacks immutable document date metadata. Build the collection index again"
            )));
        }
        if legacy && !prefixes.is_empty() {
            let has_path: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT FROM collection_chunks c JOIN chunk_provenance p
                 USING (tenant_id, index_version_id, chunk_id)
                 WHERE c.tenant_id=$1 AND c.collection_id=$2 AND c.index_version_id=$3
                   AND p.source_path IS NOT NULL)",
            )
            .persistent(munarium_store_pg::session::named())
            .bind(&self.tenant_id)
            .bind(collection)
            .bind(version)
            .fetch_one(&mut *self.reader().await?)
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
            "date_from": dates.and_then(|d| d.from.as_deref()),
            "date_to": dates.and_then(|d| d.to.as_deref()),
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
            .fetch_all(&mut *self.reader().await?)
            .await
            .map_err(storage_err)
    }
}

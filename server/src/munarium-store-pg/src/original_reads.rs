// SPDX-License-Identifier: Apache-2.0
//! What the download of a cited original needs: who publishes it, whether the
//! cited index contains it, and the record of each read.

use crate::storage_err;
use munarium_core::Result;
use sqlx::PgPool;

/// A document as a citation names it.
#[derive(Clone, Copy)]
pub struct Cited<'a> {
    pub index_version: &'a str,
    pub source_id: &'a str,
    pub source_hash: &'a str,
}

/// The collections whose latest policy publishes the document from
/// `collection` or as `collection`, and whether the index and the publication
/// match too. Exact matches come first. Two rows are enough to see that the
/// answer is not unique.
pub async fn publishers(
    pool: &PgPool,
    tenant: &str,
    collection: &str,
    cited: Cited<'_>,
    publication: Option<&str>,
) -> Result<Vec<(String, bool)>> {
    sqlx::query_as(
        "SELECT collection_id,
                bool_or(p->>'index_version'=$5 AND ($6::text IS NULL OR p->>'id'=$6)) AS exact
         FROM (
            SELECT DISTINCT ON(collection_id) collection_id, policy
            FROM collection_governance WHERE tenant_id=$1 ORDER BY collection_id, revision DESC
         ) latest CROSS JOIN LATERAL jsonb_array_elements(policy->'publications') p
         WHERE (collection_id=$2 OR p->>'collection'=$2)
           AND p->>'source_id'=$3 AND p->>'source_content_hash'=$4
         GROUP BY collection_id ORDER BY exact DESC LIMIT 2",
    )
    .bind(tenant)
    .bind(collection)
    .bind(cited.source_id)
    .bind(cited.source_hash)
    .bind(cited.index_version)
    .bind(publication)
    .fetch_all(pool)
    .await
    .map_err(storage_err)
}

/// Whether the index was in service and holds the document, as passages or as
/// a recorded outcome of its build.
pub async fn is_indexed(
    pool: &PgPool,
    tenant: &str,
    collection: &str,
    cited: Cited<'_>,
) -> Result<bool> {
    sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM index_versions i WHERE i.tenant_id=$1 AND i.collection_id=$2
           AND i.id=$3 AND i.activated_at IS NOT NULL AND (
              EXISTS(SELECT 1 FROM collection_chunks c WHERE c.tenant_id=$1 AND c.collection_id=$2
                 AND c.index_version_id=ANY(ARRAY[$3,(SELECT passage_base($1,$3))])
                 AND c.source_id=$4 AND c.source_hash=$5
                 AND (c.index_version_id=$3 OR NOT EXISTS(SELECT 1 FROM index_version_replaced r
                    WHERE r.tenant_id=$1 AND r.index_version_id=$3 AND r.source_id=$4)))
              OR EXISTS(SELECT 1 FROM index_source_outcomes WHERE tenant_id=$1
                 AND index_version_id=$3 AND source_id=$4 AND source_hash=$5)
              OR EXISTS(SELECT 1 FROM index_passage_places p
                 JOIN index_filter_sources f ON f.tenant_id=$1 AND f.index_version_id=$3
                 WHERE p.tenant_id=$1 AND p.index_version_id=$3
                 AND f.source_id=$4 AND f.source_hash=$5 AND f.passages>0)))",
    )
    // Plan with the collection ID, so that only its partition is locked.
    .persistent(crate::session::named())
    .bind(tenant)
    .bind(collection)
    .bind(cited.index_version)
    .bind(cited.source_id)
    .bind(cited.source_hash)
    .fetch_one(pool)
    .await
    .map_err(storage_err)
}

/// A finished read, also a refused one.
pub struct Read<'a> {
    pub uid: &'a str,
    pub collection: &'a str,
    pub cited: Cited<'a>,
    pub publication: Option<&'a str>,
    pub range: Option<&'a str>,
    pub outcome: &'a str,
}

pub async fn record(pool: &PgPool, tenant: &str, read: Read<'_>) -> Result<()> {
    sqlx::query(
        "INSERT INTO original_reads
         (tenant_id,uid,collection_id,index_version,source_id,source_hash,publication_id,requested_range,outcome)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9)",
    )
    .bind(tenant)
    .bind(read.uid)
    .bind(read.collection)
    .bind(read.cited.index_version)
    .bind(read.cited.source_id)
    .bind(read.cited.source_hash)
    .bind(read.publication)
    .bind(read.range)
    .bind(read.outcome)
    .execute(pool)
    .await
    .map_err(storage_err)?;
    Ok(())
}

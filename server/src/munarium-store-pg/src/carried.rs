// SPDX-License-Identifier: Apache-2.0
//! Results of a paid service that an earlier index version already holds: text
//! that a document service recovered and vectors that an endpoint returned.

use crate::{session, storage_err};
use munarium_core::Result;
use sqlx::{PgConnection, PgPool, Row};

/// The scope of a build. Only its own earlier versions count.
#[derive(Clone, Copy)]
pub enum Scope<'a> {
    Collection(&'a str),
    Shape(&'a str),
}

/// The source and the settings that an earlier version must have recorded.
pub struct ServiceText<'a> {
    pub tenant: &'a str,
    pub scope: Scope<'a>,
    pub source_id: &'a str,
    pub content_hash: &'a str,
    pub method: &'a str,
    pub status: &'a str,
    pub extractors: &'a str,
    pub profile_sha256: Option<&'a str>,
}

/// The text of a source in an earlier version.
pub struct EarlierText {
    pub version: String,
    /// The digest that the version recorded for the whole text.
    pub digest: Vec<u8>,
    /// The chunks that are present, joined in their order.
    pub text: Option<String>,
}

/// The newest version that holds the chunks of this source itself. A version
/// that leaves them in a base has no provenance row for them, and its base is
/// kept and has the same settings, so the base is found instead. A withdrawn
/// source has no text.
pub async fn service_text(pool: &PgPool, of: &ServiceText<'_>) -> Result<Option<EarlierText>> {
    let (scope, versions, chunks, own) = match of.scope {
        Scope::Collection(id) => (
            id,
            "v.collection_id = $4",
            "collection_chunks",
            "c.collection_id = $4 AND",
        ),
        Scope::Shape(shape) => (
            shape,
            "v.collection_id IS NULL AND v.shape_ref = $4",
            "index_chunks",
            "",
        ),
    };
    let row = sqlx::query(&format!(
        "WITH earlier AS (
             SELECT o.index_version_id, o.extracted_text_sha256
               FROM index_source_outcomes o
               JOIN index_versions v
                 ON v.tenant_id = o.tenant_id AND v.id = o.index_version_id
              WHERE o.tenant_id = $1 AND o.source_id = $2 AND o.source_hash = $3
                AND o.extraction_method = $5 AND o.extraction_status = $6
                AND {versions}
                AND v.manifest->>'extractors' = $7
                AND (v.manifest->>'extraction_profile_sha256') IS NOT DISTINCT FROM $8
                AND EXISTS (SELECT 1 FROM chunk_provenance p
                             WHERE p.tenant_id = o.tenant_id
                               AND p.index_version_id = o.index_version_id
                               AND p.chunk_id = o.source_id || '#0'
                               AND p.metadata->'location'->'unit' = 'null'::jsonb)
                AND NOT EXISTS (SELECT 1 FROM source_retention r
                                 WHERE r.tenant_id = o.tenant_id
                                   AND r.source_id = o.source_id AND r.denied)
              ORDER BY v.built_at DESC, v.id LIMIT 1)
         SELECT e.index_version_id, e.extracted_text_sha256,
                (SELECT string_agg(c.text, '' ORDER BY c.ordinal) FROM {chunks} c
                  WHERE {own} c.tenant_id = $1 AND c.index_version_id = e.index_version_id
                    AND c.source_id = $2) AS text
           FROM earlier e"
    ))
    .persistent(session::named())
    .bind(of.tenant)
    .bind(of.source_id)
    .bind(of.content_hash)
    .bind(scope)
    .bind(of.method)
    .bind(of.status)
    .bind(of.extractors)
    .bind(of.profile_sha256)
    .fetch_optional(pool)
    .await
    .map_err(storage_err)?;
    Ok(row.map(|row| EarlierText {
        version: row.get("index_version_id"),
        digest: row.get("extracted_text_sha256"),
        text: row.get("text"),
    }))
}

/// The tables of vectors: one for the standard number of dimensions, one for
/// every other.
#[derive(Clone, Copy)]
pub enum Vectors {
    Standard,
    Any,
}

impl Vectors {
    fn table(self) -> &'static str {
        match self {
            Self::Standard => "semantic_chunk_vectors",
            Self::Any => "semantic_chunk_vectors_any",
        }
    }
}

/// An earlier version of the collection with vectors of the same space. Its
/// descriptor need not name the dimensions, so they are compared too. One
/// that was in use comes first, because its vectors are complete.
pub async fn earlier_vectors(
    pool: &PgPool,
    tenant: &str,
    collection: &str,
    index_version: &str,
    vectors: Vectors,
) -> Result<Option<String>> {
    let table = vectors.table();
    sqlx::query_scalar(&format!(
        "SELECT p.id FROM index_versions p
           JOIN index_versions n ON n.tenant_id = p.tenant_id AND n.id = $3
          WHERE p.tenant_id = $1 AND p.collection_id = $2 AND p.id <> $3
            AND p.manifest->'semantic'->>'identity' = n.manifest->'semantic'->>'identity'
            AND p.manifest->'semantic'->>'dims' = n.manifest->'semantic'->>'dims'
            AND EXISTS (SELECT 1 FROM {table} v
                         WHERE v.tenant_id = $1 AND v.collection_id = $2
                           AND v.index_version_id = p.id)
          ORDER BY (p.activated_at IS NOT NULL) DESC, p.built_at DESC, p.id LIMIT 1"
    ))
    .bind(tenant)
    .bind(collection)
    .bind(index_version)
    .fetch_optional(pool)
    .await
    .map_err(storage_err)
}

/// Chunks that one call of [`copy_vectors`] looks at. It bounds how long the
/// caller's transaction holds its locks and limits no collection.
const CHUNKS_PER_COPY: i64 = 1000;

/// Copy the vectors of the next chunks after `after` whose text is the same in
/// the earlier version. Returns how many, and the last chunk looked at, or
/// `None` at the end. A chunk of a withdrawn source gets no vector.
pub async fn copy_vectors(
    conn: &mut PgConnection,
    tenant: &str,
    collection: &str,
    (from, to): (&str, &str),
    vectors: Vectors,
    after: &str,
) -> Result<(u64, Option<String>)> {
    let table = vectors.table();
    let (columns, values) = match vectors {
        Vectors::Standard => ("embedding", "v.embedding"),
        Vectors::Any => ("dims, embedding", "v.dims, v.embedding"),
    };
    let (copied, last): (i64, Option<String>) = sqlx::query_as(&format!(
        "WITH page AS MATERIALIZED (
             SELECT c.chunk_id, c.source_id, c.text FROM collection_chunks c
              WHERE c.tenant_id = $1 AND c.collection_id = $2 AND c.index_version_id = $3
                AND c.chunk_id > $5
              ORDER BY c.chunk_id LIMIT $6),
         copied AS (
             INSERT INTO {table}
                 (tenant_id, collection_id, index_version_id, chunk_id, {columns})
             SELECT $1, $2, $3, page.chunk_id, {values}
               FROM page
               JOIN collection_chunks o
                 ON o.tenant_id = $1 AND o.collection_id = $2 AND o.index_version_id = $4
                AND o.chunk_id = page.chunk_id AND o.text = page.text
               JOIN {table} v
                 ON v.tenant_id = $1 AND v.index_version_id = $4 AND v.chunk_id = page.chunk_id
              WHERE NOT EXISTS (
                    SELECT 1 FROM source_retention r
                     WHERE r.tenant_id = $1 AND r.source_id = page.source_id AND r.denied)
             ON CONFLICT (tenant_id, index_version_id, chunk_id) DO NOTHING
             RETURNING 1)
         SELECT (SELECT count(*) FROM copied), (SELECT max(chunk_id) FROM page)"
    ))
    .persistent(session::named())
    .bind(tenant)
    .bind(collection)
    .bind(to)
    .bind(from)
    .bind(after)
    .bind(CHUNKS_PER_COPY)
    .fetch_one(conn)
    .await
    .map_err(storage_err)?;
    Ok((u64::try_from(copied).unwrap_or_default(), last))
}

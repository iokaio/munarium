// SPDX-License-Identifier: Apache-2.0
//! Semantic index storage (ClearView IR-2).
//!
//! A semantic index is an ordinary collection index version whose identity
//! also names a semantic embedding space, plus one companion vector per chunk.
//! Migration 0080 stores 1,024-dimensional vectors in `semantic_chunk_vectors`;
//! migration 0091 stores other supported dimensions in `semantic_chunk_vectors_any`.
//! The existing `VECTOR(256)`
//! columns, their HNSW indexes and the hash embedder are untouched: the
//! semantic index is a NEW index id built beside the existing one and
//! activated by the same pointer swap, so rollback is the reverse swap.
//!
//! The legacy 1,024-dimension companion column is unchanged. Other supported
//! dimensions use a separate dimensionless column. Both use exact scans of one
//! index version; approximate indexing remains future work.
//!
//! A semantic index with its passages only in parts has its vectors there too.
//! The tables then hold only those of the part that is being built, so that an
//! interrupted build does not pay for them again.

use std::collections::HashMap;

use munarium_core::retrieval::{IndexVersion, PreparedSearchQuery, SearchResult};
use munarium_core::{KernelError, Result};
use munarium_store_pg::search_deadline::reader;
use pgvector::Vector;
use sqlx::Row;

use crate::filter_sources::only_sources;
use crate::{storage_err, PgRetrieval};

/// The legacy dimension stored in migration 0080's fixed-width column.
pub const SEMANTIC_DIMS: usize = 1024;

/// Supported semantic dimensions, bounded for exact-scan storage and cost.
pub const SEMANTIC_DIMENSIONS: std::ops::RangeInclusive<usize> = 64..=4096;

/// The table that holds the vectors of `dims` dimensions.
pub(crate) fn vector_table(dims: usize) -> &'static str {
    match dims {
        SEMANTIC_DIMS => "semantic_chunk_vectors",
        _ => "semantic_chunk_vectors_any",
    }
}

/// A semantic embedding space: what a passage vector in a semantic index
/// means. Two spaces with different identities are never compared.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SemanticSpace {
    /// `sem-` and 16 hex digits of the digest of every parameter that changes
    /// the vectors (provider configuration, endpoint fingerprint, served
    /// model, dimension, instructions, normalization, truncation).
    pub identity: String,
    pub dimensions: usize,
    /// The non-secret parameters the identity digests, recorded in the
    /// manifest so an operator can see what the index was built with.
    pub descriptor: serde_json::Value,
}

impl SemanticSpace {
    /// Derive a space from its descriptor. The identity is the digest of the
    /// descriptor's canonical (sorted-key) JSON text.
    pub fn from_descriptor(descriptor: serde_json::Value, dimensions: usize) -> Result<Self> {
        if !SEMANTIC_DIMENSIONS.contains(&dimensions) {
            return Err(KernelError::InvalidInput(format!(
                "semantic indexes support {} to {} dimensions; the binding declares {dimensions}",
                SEMANTIC_DIMENSIONS.start(),
                SEMANTIC_DIMENSIONS.end()
            )));
        }
        use sha2::Digest as _;
        // serde_json's map is ordered by key, so this text is canonical.
        let canonical = descriptor.to_string();
        let digest = hex::encode(sha2::Sha256::digest(canonical.as_bytes()));
        Ok(Self {
            identity: format!("sem-{}", &digest[..16]),
            dimensions,
            descriptor,
        })
    }

    /// The manifest block a semantic index records.
    pub fn manifest(&self) -> serde_json::Value {
        serde_json::json!({
            "identity": self.identity,
            "dims": self.dimensions,
            "descriptor": self.descriptor,
        })
    }

    /// The provenance fingerprint a search over this space reports.
    pub fn fingerprint(&self) -> String {
        format!("endpoint/{}/{}", self.identity, self.dimensions)
    }
}

/// A query vector in a semantic space, prepared by the coordinator.
#[derive(Debug, Clone)]
pub struct SemanticQuery {
    pub vector: Vec<f32>,
    /// The envelope's `provider_fingerprint` for this search.
    pub fingerprint: String,
}

/// How far a semantic index's companion vectors cover its chunks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SemanticCoverage {
    pub chunks: i64,
    pub vectors: i64,
}

impl SemanticCoverage {
    pub fn complete(&self) -> bool {
        self.chunks > 0 && self.chunks == self.vectors
    }
}

impl PgRetrieval {
    /// Build (or find) the semantic index for `space`, never activated.
    ///
    /// The chunks are produced by the ordinary collection build under the
    /// semantic identity, so a repeated call with the same sources and space
    /// returns the same index id and resumes the vector fill where it stopped.
    pub async fn build_semantic_index(
        &self,
        collection_id: &str,
        max_chars: usize,
        watermark_seq: u64,
        space: &SemanticSpace,
    ) -> Result<IndexVersion> {
        self.build_collection_index_with(
            collection_id,
            max_chars,
            watermark_seq,
            false,
            Some(space),
        )
        .await
    }

    /// Build or reuse logical chunks inside a coordinated semantic observation.
    pub async fn build_semantic_index_measured(
        &self,
        collection_id: &str,
        max_chars: usize,
        watermark_seq: u64,
        space: &SemanticSpace,
        timer: &mut crate::index_build_metrics::IndexBuildTimer<'_>,
    ) -> Result<IndexVersion> {
        self.build_collection_index_inner(
            collection_id,
            max_chars,
            watermark_seq,
            false,
            Some(space),
            timer,
        )
        .await
    }

    /// The semantic identity and dimension an index version records, or
    /// `None` for a hash index (every v1.4 index).
    pub async fn semantic_identity(&self, index_id: &str) -> Result<Option<(String, usize)>> {
        let row = sqlx::query(
            "SELECT manifest->'semantic'->>'identity' AS identity,
                    (manifest->'semantic'->>'dims')::int AS dims
               FROM index_versions WHERE tenant_id = $1 AND id = $2",
        )
        .bind(&self.tenant_id)
        .bind(index_id)
        .fetch_optional(&mut *self.reader().await?)
        .await
        .map_err(storage_err)?;
        Ok(row.and_then(|r| {
            let identity: Option<String> = r.get("identity");
            let dims: Option<i32> = r.get("dims");
            Some((identity?, usize::try_from(dims?).ok()?))
        }))
    }

    pub(crate) async fn semantic_dimensions(
        &self,
        collection_id: &str,
        index_id: &str,
    ) -> Result<usize> {
        let dims: Option<i32> = sqlx::query_scalar(
            "SELECT (manifest->'semantic'->>'dims')::int FROM index_versions
              WHERE tenant_id = $1 AND collection_id = $2 AND id = $3",
        )
        .bind(&self.tenant_id)
        .bind(collection_id)
        .bind(index_id)
        .fetch_optional(&mut *self.reader().await?)
        .await
        .map_err(storage_err)?
        .flatten();
        let dims = dims
            .and_then(|d| usize::try_from(d).ok())
            .filter(|d| SEMANTIC_DIMENSIONS.contains(d))
            .ok_or_else(|| {
                KernelError::InvalidInput("semantic index dimension unavailable".into())
            })?;
        Ok(dims)
    }

    /// Up to `limit` permitted chunks without vectors, in chunk order. Apply
    /// retention in the same statement that reads the text for embedding.
    pub async fn semantic_chunks_pending(
        &self,
        collection_id: &str,
        index_id: &str,
        limit: i64,
    ) -> Result<Vec<(String, String)>> {
        let dims = self.semantic_dimensions(collection_id, index_id).await?;
        let vectors = vector_table(dims);
        let sql = format!(
            "SELECT c.chunk_id, c.text FROM collection_chunks c
              WHERE c.tenant_id = $1 AND c.collection_id = $2 AND c.index_version_id = $3
                AND NOT EXISTS (
                    SELECT 1 FROM source_retention r
                     WHERE r.tenant_id = c.tenant_id AND r.source_id = c.source_id AND r.denied)
                AND NOT EXISTS (
                    SELECT 1 FROM {vectors} v
                     WHERE v.tenant_id = c.tenant_id AND v.index_version_id = c.index_version_id
                       AND v.chunk_id = c.chunk_id)
              ORDER BY c.chunk_id LIMIT $4"
        );
        let rows = sqlx::query(&sql)
            .persistent(munarium_store_pg::session::named())
            .bind(&self.tenant_id)
            .bind(collection_id)
            .bind(index_id)
            .bind(limit)
            .fetch_all(&self.pool)
            .await
            .map_err(storage_err)?;
        Ok(rows
            .into_iter()
            .map(|r| (r.get("chunk_id"), r.get("text")))
            .collect())
    }

    /// Write one batch of validated vectors. Under a build-job fence the write
    /// commits only while the claim is current (ClearView R4); a superseded
    /// execution writes nothing.
    pub async fn write_semantic_vectors(
        &self,
        collection_id: &str,
        index_id: &str,
        rows: &[(String, Vec<f32>)],
        fence: Option<&munarium_store_pg::jobs::JobFence>,
    ) -> Result<()> {
        let dims = self.semantic_dimensions(collection_id, index_id).await?;
        if rows.iter().any(|(_, v)| v.len() != dims) {
            return Err(KernelError::InvalidInput(
                "semantic vectors must have the supported dimension".into(),
            ));
        }
        let mut tx = self.pool.begin().await.map_err(storage_err)?;
        if let Some(fence) = fence {
            fence.require_tenant(&self.tenant_id)?;
            if !munarium_store_pg::jobs::lock_generation(&mut tx, fence).await? {
                return Err(fence.stale());
            }
        }
        let ids: Vec<String> = rows.iter().map(|(id, _)| id.clone()).collect();
        let vectors: Vec<Vector> = rows.iter().map(|(_, v)| Vector::from(v.clone())).collect();
        let sql = if dims == SEMANTIC_DIMS {
            "INSERT INTO semantic_chunk_vectors
                 (tenant_id, collection_id, index_version_id, chunk_id, embedding)
             SELECT $1, $2, $3, u.chunk_id, u.embedding
               FROM UNNEST($4::text[], $5::vector[]) AS u(chunk_id, embedding)
             ON CONFLICT (tenant_id, index_version_id, chunk_id) DO NOTHING"
        } else {
            "INSERT INTO semantic_chunk_vectors_any
                 (tenant_id, collection_id, index_version_id, chunk_id, dims, embedding)
             SELECT $1, $2, $3, u.chunk_id, vector_dims(u.embedding), u.embedding
               FROM UNNEST($4::text[], $5::vector[]) AS u(chunk_id, embedding)
             ON CONFLICT (tenant_id, index_version_id, chunk_id) DO NOTHING"
        };
        sqlx::query(sql)
            .bind(&self.tenant_id)
            .bind(collection_id)
            .bind(index_id)
            .bind(&ids)
            .bind(&vectors)
            .execute(&mut *tx)
            .await
            .map_err(storage_err)?;
        tx.commit().await.map_err(storage_err)
    }

    /// Chunks and companion vectors of one semantic index.
    pub async fn semantic_coverage(
        &self,
        collection_id: &str,
        index_id: &str,
    ) -> Result<SemanticCoverage> {
        let dims = self.semantic_dimensions(collection_id, index_id).await?;
        if self.in_parts(index_id).await? {
            return self.coverage_in_parts(collection_id, index_id).await;
        }
        let vectors = vector_table(dims);
        let sql = format!(
            "SELECT
                (SELECT count(*) FROM collection_chunks
                  WHERE tenant_id = $1 AND collection_id = $2 AND index_version_id = $3) AS chunks,
                (SELECT count(*) FROM {vectors}
                  WHERE tenant_id = $1 AND collection_id = $2 AND index_version_id = $3) AS vectors"
        );
        let row = sqlx::query(&sql)
            .persistent(munarium_store_pg::session::named())
            .bind(&self.tenant_id)
            .bind(collection_id)
            .bind(index_id)
            .fetch_one(&self.pool)
            .await
            .map_err(storage_err)?;
        Ok(SemanticCoverage {
            chunks: row.get("chunks"),
            vectors: row.get("vectors"),
        })
    }

    /// The artifact of such a version holds a learned vector for every passage,
    /// or it was never published. It counts only if it names the embedding space
    /// of the version and if each of its parts is verified, as for a search.
    async fn coverage_in_parts(
        &self,
        collection_id: &str,
        index_id: &str,
    ) -> Result<SemanticCoverage> {
        let chunks = self.passages(collection_id, index_id).count().await?;
        let published: bool = sqlx::query_scalar(
            r#"SELECT EXISTS (
                SELECT FROM index_artifact_bindings b
                  JOIN index_artifacts a
                    ON a.tenant_id = $1 AND a.index_version_id = b.index_version_id
                   AND a.artifact_id = b.artifact_id AND a.state = 'verified'
                  JOIN index_versions v ON v.tenant_id = $1 AND v.id = b.index_version_id
                   AND v.manifest->'semantic'->>'identity' = jsonb_path_query_first(
                           a.artifact_plan,
                           '$.shaper.decisions[*] ? (@.setting == "vector.space").chosen'
                       ) #>> '{}'
                 WHERE b.tenant_id = $1 AND b.index_version_id = $2
                   AND b.slot IN ('serving', 'staged')
                   AND NOT EXISTS (
                       SELECT FROM index_artifact_members m
                         LEFT JOIN index_artifacts part
                           ON part.tenant_id = $1
                          AND part.index_version_id = m.part_index_version_id
                          AND part.artifact_id = m.part_artifact_id
                        WHERE m.tenant_id = $1 AND m.index_version_id = b.index_version_id
                          AND m.artifact_id = b.artifact_id
                          AND part.state IS DISTINCT FROM 'verified'))"#,
        )
        .bind(&self.tenant_id)
        .bind(index_id)
        .fetch_one(&self.pool)
        .await
        .map_err(storage_err)?;
        Ok(SemanticCoverage {
            chunks,
            vectors: if published { chunks } else { 0 },
        })
    }

    /// The learned vectors of `passages`, each an ID with the SHA-256 of its
    /// text, as far as PostgreSQL has them. They belong to `index_id`, or to
    /// the semantic index `base` if that one has the same embedding space and an
    /// equal passage. Nobody then pays for them again.
    pub async fn known_semantic_vectors(
        &self,
        collection_id: &str,
        index_id: &str,
        base: Option<&str>,
        passages: &[(&str, [u8; 32])],
    ) -> Result<HashMap<String, Vec<f32>>> {
        let dims = self.semantic_dimensions(collection_id, index_id).await?;
        let ids: Vec<&str> = passages.iter().map(|(id, _)| *id).collect();
        let texts: Vec<&[u8]> = passages.iter().map(|(_, sha256)| &sha256[..]).collect();
        let sql = format!(
            "SELECT p.chunk_id, v.embedding
               FROM unnest($5::text[], $6::bytea[]) AS p(chunk_id, text_sha256)
               JOIN {vectors} v
                 ON v.tenant_id = $1 AND v.collection_id = $2 AND v.chunk_id = p.chunk_id
                AND v.index_version_id IN ($3, $4)
              WHERE v.index_version_id = $3
                 OR EXISTS (
                    SELECT FROM index_versions own
                      JOIN index_versions base
                        ON base.tenant_id = $1 AND base.id = $4
                       AND base.manifest->'semantic'->'identity'
                           = own.manifest->'semantic'->'identity'
                       AND base.manifest->'semantic'->'dims' = own.manifest->'semantic'->'dims'
                      JOIN collection_chunks c
                        ON c.tenant_id = $1 AND c.collection_id = $2 AND c.index_version_id = $4
                       AND c.chunk_id = p.chunk_id
                       AND sha256(convert_to(c.text, 'UTF8')) = p.text_sha256
                     WHERE own.tenant_id = $1 AND own.id = $3)
              -- The last one counts, so the version's own vector.
              ORDER BY v.index_version_id = $3",
            vectors = vector_table(dims)
        );
        let rows = sqlx::query(&sql)
            .persistent(munarium_store_pg::session::named())
            .bind(&self.tenant_id)
            .bind(collection_id)
            .bind(index_id)
            .bind(base)
            .bind(&ids)
            .bind(&texts)
            .fetch_all(&self.pool)
            .await
            .map_err(storage_err)?;
        Ok(rows
            .into_iter()
            .map(|r| (r.get("chunk_id"), r.get::<Vector, _>("embedding").to_vec()))
            .collect())
    }

    /// Delete the vectors that the build of a version in parts kept for its
    /// next part. That part is published and holds them.
    pub async fn drop_kept_vectors(&self, collection_id: &str, index_id: &str) -> Result<()> {
        let dims = self.semantic_dimensions(collection_id, index_id).await?;
        sqlx::query(&format!(
            "DELETE FROM {} v
              WHERE v.tenant_id = $1 AND v.collection_id = $2 AND v.index_version_id = $3
                AND EXISTS (SELECT FROM index_passage_places p
                             WHERE p.tenant_id = $1 AND p.index_version_id = $3)",
            vector_table(dims)
        ))
        .bind(&self.tenant_id)
        .bind(collection_id)
        .bind(index_id)
        .execute(&self.pool)
        .await
        .map_err(storage_err)?;
        Ok(())
    }

    /// Search one collection's semantic index: the ordinary lexical leg and
    /// fusion, with the vector leg over the companion vectors.
    pub async fn search_collection_semantic(
        &self,
        collection_id: &str,
        prepared: &PreparedSearchQuery,
        index_id: &str,
        query: &SemanticQuery,
    ) -> Result<SearchResult> {
        self.search_restricted(collection_id, prepared, index_id, Some(query), None)
            .await
    }

    /// The caller resolves the allowed sources from this exact collection version.
    /// An empty set is distinct from no restriction.
    pub async fn search_restricted(
        &self,
        collection_id: &str,
        prepared: &PreparedSearchQuery,
        index_id: &str,
        semantic: Option<&SemanticQuery>,
        sources: Option<&crate::SourceFilter>,
    ) -> Result<SearchResult> {
        if let Some(query) = semantic {
            let dims = self.semantic_dimensions(collection_id, index_id).await?;
            if query.vector.len() != dims {
                return Err(KernelError::InvalidInput(
                    "a semantic query vector must have the supported dimension".into(),
                ));
            }
        }
        self.search_collection_leg(
            collection_id,
            prepared,
            Some(index_id),
            semantic,
            sources,
            None,
        )
        .await
    }

    /// The semantic vector leg's candidates, with the same columns and
    /// content-demotion rules as the hash leg.
    pub(crate) async fn semantic_vector_leg(
        &self,
        collection_id: &str,
        index_id: &str,
        query: &SemanticQuery,
        limit: i64,
        demotions_json: &serde_json::Value,
        sources: Option<&crate::SourceFilter>,
    ) -> Result<Vec<sqlx::postgres::PgRow>> {
        // The entry point validated this length against the immutable index manifest.
        let table = vector_table(query.vector.len());
        let rules = "WITH rules AS (
                SELECT (rule->>'vector_distance_penalty')::double precision AS penalty,
                       CASE WHEN rule->>'match' = 'phrase'
                            THEN phraseto_tsquery('english', rule->>'contains') END AS phrase,
                       CASE WHEN rule->>'match' = 'phrase'
                            THEN NULL ELSE lower(rule->>'contains') END AS marker
                  FROM jsonb_array_elements($6::jsonb) AS rule
             )";
        let penalty = "COALESCE((
                        SELECT MAX(rules.penalty)
                          FROM rules
                         WHERE (rules.phrase IS NOT NULL AND candidates.ts @@ rules.phrase)
                            OR (rules.marker IS NOT NULL
                                AND strpos(lower(candidates.text), rules.marker) > 0)
                    ), 0.0::double precision)";
        let fetch = async |sql: String| {
            let mut statement = sqlx::query(&sql)
                .persistent(munarium_store_pg::session::named())
                .bind(&self.tenant_id)
                .bind(collection_id)
                .bind(index_id)
                .bind(Vector::from(query.vector.clone()))
                .bind(limit)
                .bind(demotions_json);
            if let Some(filter) = sources {
                statement = statement.bind(&filter.0);
            }
            statement.fetch_all(&mut *reader(&self.pool).await?).await
        };
        // Without a filter the nearest vectors are chosen first, and then each
        // one's passage is read by its key. That costs about half as much as
        // joining every vector of the version to its passage.
        if sources.is_none() {
            let sql = format!(
                "{rules}, nearest AS (
                    SELECT v.chunk_id, (v.embedding <=> $4) AS raw_distance
                      FROM {table} v
                     WHERE v.tenant_id = $1 AND v.collection_id = $2 AND v.index_version_id = $3
                     ORDER BY v.embedding <=> $4, v.chunk_id
                     LIMIT $5
                 )
                 SELECT candidates.chunk_id, candidates.source_id, candidates.source_hash, candidates.text,
                        nearest.raw_distance + {penalty} AS distance
                   FROM nearest
                  CROSS JOIN LATERAL (
                        SELECT c.chunk_id, c.source_id, c.source_hash, c.text, c.ts
                          FROM collection_chunks c
                         WHERE c.tenant_id = $1 AND c.collection_id = $2 AND c.index_version_id = $3
                           AND c.chunk_id = nearest.chunk_id
                         LIMIT 1
                   ) AS candidates
                  ORDER BY distance, candidates.chunk_id"
            );
            match fetch(sql).await {
                Ok(rows) if rows.len() as i64 >= limit => return Ok(rows),
                // Fewer rows than asked for: a version with few passages, or a
                // vector without a passage among the nearest.
                Ok(_) => {}
                // Data that the distance refuses, such as a vector of another
                // width.
                Err(sqlx::Error::Database(error))
                    if error.code().is_some_and(|code| code.starts_with("22")) => {}
                Err(error) => return Err(storage_err(error)),
            }
            // Nothing in the database excludes a vector without a passage, of
            // any width, so the statement below, which drops it before it
            // measures a distance or applies the limit, answers instead.
        }
        let only = only_sources(sources, 7);
        let sql = format!(
            "{rules}
             SELECT candidates.chunk_id, candidates.source_id, candidates.source_hash, candidates.text,
                    candidates.raw_distance + {penalty} AS distance
               FROM (
                    SELECT c.chunk_id, c.source_id, c.source_hash, c.text, c.ts,
                           (v.embedding <=> $4) AS raw_distance
                      FROM {table} v
                      JOIN collection_chunks c
                        ON c.tenant_id = v.tenant_id AND c.collection_id = v.collection_id
                       AND c.index_version_id = v.index_version_id AND c.chunk_id = v.chunk_id
                     WHERE v.tenant_id = $1 AND v.collection_id = $2 AND v.index_version_id = $3
                       {only}
                     ORDER BY v.embedding <=> $4, v.chunk_id
                     LIMIT $5
               ) AS candidates
              ORDER BY distance, candidates.chunk_id"
        );
        fetch(sql).await.map_err(storage_err)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_1024_identity_is_byte_stable() {
        use sha2::Digest as _;
        let descriptor = serde_json::json!({
            "provider_config": "test-config", "endpoint": "test-endpoint", "model": "test-model",
            "dims": 1024, "query_instruction": "", "passage_instruction": "",
            "normalize": "l2", "truncation": "refuse",
        });
        let canonical = descriptor.to_string();
        assert_eq!(
            canonical,
            r#"{"dims":1024,"endpoint":"test-endpoint","model":"test-model","normalize":"l2","passage_instruction":"","provider_config":"test-config","query_instruction":"","truncation":"refuse"}"#
        );
        assert_eq!(
            hex::encode(sha2::Sha256::digest(canonical.as_bytes())),
            "c254604e653e6d8903e8eccc4182198e5248829c3fffc5a09165f9f77073663b"
        );
        let space = SemanticSpace::from_descriptor(descriptor, 1024).unwrap();
        assert_eq!(space.identity, "sem-c254604e653e6d89");
        assert_eq!(space.fingerprint(), "endpoint/sem-c254604e653e6d89/1024");
        assert_eq!(space.manifest()["descriptor"].to_string(), canonical);
    }

    #[test]
    fn the_identity_digests_every_descriptor_parameter() {
        let a = SemanticSpace::from_descriptor(
            serde_json::json!({"model": "m", "query_instruction": "q"}),
            SEMANTIC_DIMS,
        )
        .unwrap();
        let b = SemanticSpace::from_descriptor(
            serde_json::json!({"query_instruction": "q", "model": "m"}),
            SEMANTIC_DIMS,
        )
        .unwrap();
        let c = SemanticSpace::from_descriptor(
            serde_json::json!({"model": "m", "query_instruction": "r"}),
            SEMANTIC_DIMS,
        )
        .unwrap();
        assert_eq!(a.identity, b.identity, "key order is not identity");
        assert_ne!(
            a.identity, c.identity,
            "an instruction change is a new space"
        );
        assert!(a.identity.starts_with("sem-") && a.identity.len() == 20);
        for dims in [64, 384, 768, 1024, 4096] {
            assert!(SemanticSpace::from_descriptor(serde_json::json!({}), dims).is_ok());
        }
        for dims in [0, 63, 4097] {
            assert!(SemanticSpace::from_descriptor(serde_json::json!({}), dims).is_err());
        }
    }
}

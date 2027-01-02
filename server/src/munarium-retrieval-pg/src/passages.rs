// SPDX-License-Identifier: Apache-2.0
//! Every read of a collection version's passages that is not a search.
//!
//! A version can leave the passages of unchanged documents in its base
//! version, see [`crate::changed_rows`]. The readers of this module return the
//! passages of the whole version, so their callers do not need to know where
//! these are stored. For a version in parts, see [`crate::in_parts`], they
//! answer from its document rows. What needs the text is refused here.

use serde_json::Value;
use sha2::Digest as _;
use sqlx::postgres::PgRow;
use sqlx::Row as _;

use munarium_core::{KernelError, Result};

use crate::export::{DocumentSpan, ExportedChunk, ExportedSource, EXPORT_PAGE};
use crate::{storage_err, PgRetrieval};

/// The rows `c` of version $3. Every query itself names tenant $1 and
/// collection $2.
macro_rules! of_version {
    () => {
        "
           AND c.index_version_id = ANY(ARRAY[$3, (SELECT passage_base($1, $3))])
           AND NOT EXISTS (
               SELECT FROM index_version_replaced r
                WHERE r.tenant_id = $1 AND r.index_version_id = $3 AND r.source_id = c.source_id
                  AND c.index_version_id <> $3)"
    };
}

/// The passages of one collection version.
pub(crate) struct Passages<'a> {
    pg: &'a PgRetrieval,
    collection: &'a str,
    version: &'a str,
}

/// A row with its place, as the location report compares it.
pub(crate) struct Placed {
    pub chunk_id: String,
    pub ordinal: i32,
    pub source_hash: String,
    pub text: String,
    pub source_path: Option<String>,
    pub metadata: Value,
}

/// How many passages one page of a location report reads.
pub(crate) const PLACED_PAGE: usize = 256;

impl PgRetrieval {
    /// The caller has checked that the version may be read.
    pub(crate) fn passages<'a>(&'a self, collection: &'a str, version: &'a str) -> Passages<'a> {
        Passages {
            pg: self,
            collection,
            version,
        }
    }
}

impl Passages<'_> {
    async fn in_parts(&self) -> Result<bool> {
        sqlx::query_scalar(
            "SELECT EXISTS (SELECT FROM index_passage_places p
                              JOIN index_versions v
                                ON v.tenant_id = p.tenant_id AND v.id = p.index_version_id
                             WHERE p.tenant_id = $1 AND p.index_version_id = $2
                               AND v.collection_id = $3)",
        )
        .bind(&self.pg.tenant_id)
        .bind(self.version)
        .bind(self.collection)
        .fetch_one(&mut *self.pg.reader().await?)
        .await
        .map_err(storage_err)
    }

    async fn need_rows(&self) -> Result<()> {
        match self.in_parts().await? {
            true => Err(crate::in_parts::only_in_parts(self.version)),
            false => Ok(()),
        }
    }

    /// The number of passages.
    pub async fn count(&self) -> Result<i64> {
        if self.in_parts().await? {
            return sqlx::query_scalar(
                "SELECT COALESCE(sum(passages), 0)::bigint FROM index_filter_sources
                  WHERE tenant_id = $1 AND index_version_id = $2",
            )
            .bind(&self.pg.tenant_id)
            .bind(self.version)
            .fetch_one(self.pg.pool())
            .await
            .map_err(storage_err);
        }
        sqlx::query_scalar(concat!(
            "SELECT count(*) FROM collection_chunks c
              WHERE c.tenant_id = $1 AND c.collection_id = $2",
            of_version!()
        ))
        // Plan with the collection ID, so that only its partition is locked.
        .persistent(munarium_store_pg::session::named())
        .bind(&self.pg.tenant_id)
        .bind(self.collection)
        .bind(self.version)
        .fetch_one(self.pg.pool())
        .await
        .map_err(storage_err)
    }

    /// The number of passages, and whether they have vectors.
    pub async fn count_and_vectors(&self) -> Result<(i64, bool)> {
        if self.in_parts().await? {
            // Every part is built with vectors.
            return self.count().await.map(|passages| (passages, passages > 0));
        }
        sqlx::query_as(concat!(
            "SELECT count(*), count(c.embedding) > 0 FROM collection_chunks c
              WHERE c.tenant_id = $1 AND c.collection_id = $2",
            of_version!()
        ))
        .persistent(munarium_store_pg::session::named())
        .bind(&self.pg.tenant_id)
        .bind(self.collection)
        .bind(self.version)
        .fetch_one(self.pg.pool())
        .await
        .map_err(storage_err)
    }

    /// The documents that have passages, in the order of their chunks.
    pub async fn documents(&self) -> Result<Vec<DocumentSpan>> {
        if self.in_parts().await? {
            // In the order in which a build reads its documents.
            return sqlx::query_as(
                "SELECT source_id, passages, '' AS first, '' AS last FROM index_filter_sources
                  WHERE tenant_id = $1 AND index_version_id = $2 AND passages > 0
                  ORDER BY source_id",
            )
            .bind(&self.pg.tenant_id)
            .bind(self.version)
            .fetch_all(self.pg.pool())
            .await
            .map_err(storage_err);
        }
        sqlx::query_as(concat!(
            "SELECT c.source_id, count(*) AS passages, min(c.chunk_id) AS first,
                    max(max(c.chunk_id)) OVER (ORDER BY min(c.chunk_id)) AS last
               FROM collection_chunks c
              WHERE c.tenant_id = $1 AND c.collection_id = $2",
            of_version!(),
            " GROUP BY c.source_id ORDER BY min(c.chunk_id)"
        ))
        .persistent(munarium_store_pg::session::named())
        .bind(&self.pg.tenant_id)
        .bind(self.collection)
        .bind(self.version)
        .fetch_all(self.pg.pool())
        .await
        .map_err(storage_err)
    }

    /// The documents as the version holds them, with their present names.
    pub async fn sources(&self) -> Result<Vec<ExportedSource>> {
        if self.in_parts().await? {
            return sqlx::query_as(
                "SELECT f.source_id, COALESCE(s.filename, f.source_id) AS logical_path,
                        f.source_hash AS content_sha256, s.media_type
                   FROM index_filter_sources f
                   LEFT JOIN sources s ON s.tenant_id = f.tenant_id AND s.source_id = f.source_id
                  WHERE f.tenant_id = $1 AND f.index_version_id = $2 AND f.passages > 0
                  ORDER BY f.source_id",
            )
            .bind(&self.pg.tenant_id)
            .bind(self.version)
            .fetch_all(self.pg.pool())
            .await
            .map_err(storage_err);
        }
        let rows = sqlx::query(concat!(
            "SELECT DISTINCT c.source_id, c.source_hash,
                    COALESCE(s.filename, c.source_id) AS logical_path, s.media_type
               FROM collection_chunks c
               LEFT JOIN sources s ON s.tenant_id = c.tenant_id AND s.source_id = c.source_id
              WHERE c.tenant_id = $1 AND c.collection_id = $2",
            of_version!(),
            " ORDER BY c.source_id"
        ))
        .persistent(munarium_store_pg::session::named())
        .bind(&self.pg.tenant_id)
        .bind(self.collection)
        .bind(self.version)
        .fetch_all(self.pg.pool())
        .await
        .map_err(storage_err)?;
        Ok(rows
            .into_iter()
            .map(|r| ExportedSource {
                source_id: r.get("source_id"),
                logical_path: r.get("logical_path"),
                content_sha256: r.get("source_hash"),
                media_type: r.get("media_type"),
            })
            .collect())
    }

    /// Document and hash of each of `ids` that has passages here.
    pub async fn source_hashes(&self, ids: &[String]) -> Result<Vec<(String, String)>> {
        if self.in_parts().await? {
            return sqlx::query_as(
                "SELECT source_id, source_hash FROM index_filter_sources
                  WHERE tenant_id = $1 AND index_version_id = $2 AND passages > 0
                    AND source_id = ANY($3)",
            )
            .bind(&self.pg.tenant_id)
            .bind(self.version)
            .bind(ids)
            .fetch_all(&mut *self.pg.reader().await?)
            .await
            .map_err(storage_err);
        }
        sqlx::query_as(concat!(
            "SELECT DISTINCT c.source_id, c.source_hash FROM collection_chunks c
              WHERE c.tenant_id = $1 AND c.collection_id = $2",
            of_version!(),
            " AND c.source_id = ANY($4)"
        ))
        .persistent(munarium_store_pg::session::named())
        .bind(&self.pg.tenant_id)
        .bind(self.collection)
        .bind(self.version)
        .bind(ids)
        .fetch_all(&mut *self.pg.reader().await?)
        .await
        .map_err(storage_err)
    }

    /// The text of the first passage.
    pub async fn first_text(&self) -> Result<String> {
        self.need_rows().await?;
        sqlx::query_scalar(
            "(SELECT c.text, c.chunk_id FROM collection_chunks c
               WHERE c.tenant_id = $1 AND c.index_version_id = $3 AND c.collection_id = $2
               ORDER BY c.chunk_id LIMIT 1)
             UNION ALL
             (SELECT c.text, c.chunk_id FROM collection_chunks c
               WHERE c.tenant_id = $1 AND c.collection_id = $2
                 AND c.index_version_id = (
                     SELECT b.base_index_version_id FROM index_version_bases b
                      WHERE b.tenant_id = $1 AND b.index_version_id = $3)
                 AND NOT EXISTS (
                     SELECT FROM index_version_replaced r
                      WHERE r.tenant_id = $1 AND r.index_version_id = $3 AND r.source_id = c.source_id)
               ORDER BY c.chunk_id LIMIT 1)
             ORDER BY chunk_id LIMIT 1",
        )
        .persistent(munarium_store_pg::session::named())
        .bind(&self.pg.tenant_id)
        .bind(self.collection)
        .bind(self.version)
        .fetch_one(self.pg.pool())
        .await
        .map_err(storage_err)
    }

    /// How many passages the word index finds for `words`.
    pub async fn found_by_words(&self, words: &str) -> Result<i64> {
        self.need_rows().await?;
        sqlx::query_scalar(concat!(
            "SELECT count(*) FROM collection_chunks c
              WHERE c.tenant_id = $1 AND c.collection_id = $2",
            of_version!(),
            " AND c.ts @@ plainto_tsquery('english', $4)"
        ))
        .persistent(munarium_store_pg::session::named())
        .bind(&self.pg.tenant_id)
        .bind(self.collection)
        .bind(self.version)
        .bind(words)
        .fetch_one(self.pg.pool())
        .await
        .map_err(storage_err)
    }

    /// The next [`PLACED_PAGE`] passages of one document after number `after`.
    ///
    /// All rows of a document are in one version: in its own, or in the base
    /// if the document did not change.
    pub async fn of_document(&self, source: &str, after: i32) -> Result<Vec<Placed>> {
        if after < 0 {
            self.need_rows().await?;
        }
        let rows = sqlx::query(
            "SELECT c.chunk_id, c.ordinal, c.source_hash, c.text, p.source_path, p.metadata
               FROM collection_chunks c
               LEFT JOIN chunk_provenance p USING (tenant_id, index_version_id, chunk_id)
              WHERE c.tenant_id = $1 AND c.collection_id = $2
                AND c.index_version_id = (
                    SELECT CASE WHEN b.base_index_version_id IS NULL OR EXISTS (
                             SELECT FROM index_version_replaced r
                              WHERE r.tenant_id = $1 AND r.index_version_id = $3 AND r.source_id = $4)
                           THEN $3 ELSE b.base_index_version_id END
                      FROM (SELECT) one LEFT JOIN index_version_bases b
                        ON b.tenant_id = $1 AND b.index_version_id = $3)
                AND c.source_id = $4 AND c.ordinal > $5
              ORDER BY c.ordinal LIMIT $6",
        )
        .persistent(munarium_store_pg::session::named())
        .bind(&self.pg.tenant_id)
        .bind(self.collection)
        .bind(self.version)
        .bind(source)
        .bind(after)
        .bind(PLACED_PAGE as i64)
        .fetch_all(self.pg.pool())
        .await
        .map_err(storage_err)?;
        Ok(rows.into_iter().map(placed).collect())
    }

    /// The statement that reads the next page of whole passages, in the order
    /// of their chunks. It takes the version like every reader here, then the
    /// last chunk that was read, the size of the page, and for a part of the
    /// version its documents with the first and the last chunk. `learned`
    /// gives the passages of a semantic index their learned vectors.
    async fn page_statement(&self, learned: bool) -> Result<String> {
        // A semantic index is searched by its learned vectors, so these go
        // into the artifact. Its hash vectors stay behind.
        let space = match learned {
            true => self.pg.semantic_identity(self.version).await?,
            false => None,
        };
        let table = space.map(|(_, dims)| crate::semantic::vector_table(dims));
        let (embedding, vectors) = match table {
            None => ("c.embedding", String::new()),
            Some(table) => (
                "v.embedding",
                format!(
                    "LEFT JOIN {table} v
                       ON v.tenant_id = $1 AND v.collection_id = c.collection_id
                      AND v.index_version_id = c.index_version_id AND v.chunk_id = c.chunk_id"
                ),
            ),
        };
        // The rows of the version and of its base are two ordered index scans.
        // A chunk whose source row was deleted still belongs to the version, so
        // the sources are joined from the left.
        let rows = |stored: &str| {
            format!(
                "(SELECT c.chunk_id, c.source_id, c.source_hash, c.ordinal, c.text,
                    {embedding} AS embedding,
                    COALESCE(p.source_path, s.filename, c.source_id) AS source_path, p.metadata
               FROM collection_chunks c
               LEFT JOIN chunk_provenance p ON p.tenant_id=c.tenant_id AND p.index_version_id=c.index_version_id AND p.chunk_id=c.chunk_id
               LEFT JOIN sources s
                 ON s.tenant_id = c.tenant_id AND s.source_id = c.source_id
               {vectors}
              WHERE c.tenant_id = $1 AND c.collection_id = $2
                AND {stored} AND c.chunk_id > $4
                AND ($6::text[] IS NULL
                     OR (c.chunk_id >= $7 AND c.chunk_id <= $8 AND c.source_id = ANY($6)))
              ORDER BY c.chunk_id
              LIMIT $5)"
            )
        };
        Ok(format!(
            "{} UNION ALL {} ORDER BY chunk_id LIMIT $5",
            rows("c.index_version_id = $3"),
            rows(
                "c.index_version_id = (
                     SELECT b.base_index_version_id FROM index_version_bases b
                      WHERE b.tenant_id = $1 AND b.index_version_id = $3)
                 AND NOT EXISTS (
                     SELECT FROM index_version_replaced r
                      WHERE r.tenant_id = $1 AND r.index_version_id = $3 AND r.source_id = c.source_id)"
            ),
        ))
    }

    /// Whole passages, page by page in the order of their chunks. `only` limits
    /// the walk to these documents, in the order of [`Self::documents`].
    pub async fn walk(&self, only: Option<&[DocumentSpan]>) -> Result<Walk<'_>> {
        self.walk_with(only, true).await
    }

    /// Every passage as the build prepared it, so with its hash vector also in
    /// a semantic index.
    pub async fn walk_prepared(&self) -> Result<Walk<'_>> {
        self.walk_with(None, false).await
    }

    async fn walk_with(&self, only: Option<&[DocumentSpan]>, learned: bool) -> Result<Walk<'_>> {
        self.need_rows().await?;
        Ok(Walk {
            passages: self,
            statement: self.page_statement(learned).await?,
            sources: only.map(|only| only.iter().map(|d| d.source_id.clone()).collect()),
            first: only.and_then(|only| only.first()).map(|d| d.first.clone()),
            last: only.and_then(|only| only.last()).map(|d| d.last.clone()),
            after: String::new(),
        })
    }
}

/// See [`Passages::walk`].
pub(crate) struct Walk<'a> {
    passages: &'a Passages<'a>,
    statement: String,
    sources: Option<Vec<String>>,
    first: Option<String>,
    last: Option<String>,
    after: String,
}

impl Walk<'_> {
    /// The next page. An empty page is the end.
    pub async fn next(&mut self) -> Result<Vec<ExportedChunk>> {
        let Passages {
            pg,
            collection,
            version,
        } = self.passages;
        let rows = sqlx::query(&self.statement)
            .persistent(munarium_store_pg::session::named())
            .bind(&pg.tenant_id)
            .bind(collection)
            .bind(version)
            .bind(&self.after)
            .bind(EXPORT_PAGE)
            .bind(&self.sources)
            .bind(&self.first)
            .bind(&self.last)
            .fetch_all(pg.pool())
            .await
            .map_err(storage_err)?;
        if let Some(last) = rows.last() {
            self.after = last.get("chunk_id");
        }
        rows.into_iter().map(whole).collect()
    }
}

fn whole(row: PgRow) -> Result<ExportedChunk> {
    let (chunk_id, text): (String, String) = (row.get("chunk_id"), row.get("text"));
    let embedding: Option<pgvector::Vector> = row.get("embedding");
    Ok(ExportedChunk {
        text_sha256: sha2::Sha256::digest(text.as_bytes()).into(),
        source_id: row.get("source_id"),
        source_path: row.get("source_path"),
        source_hash: row.get("source_hash"),
        ordinal: u32::try_from(row.get::<i32, _>("ordinal")).map_err(|_| {
            KernelError::Storage(format!("chunk {chunk_id} has a negative ordinal"))
        })?,
        chunk_id,
        text,
        embedding: embedding.map(|v| v.to_vec()),
        metadata: row
            .get::<Option<Value>, _>("metadata")
            .unwrap_or(Value::Null),
    })
}

pub(crate) fn placed(row: PgRow) -> Placed {
    Placed {
        chunk_id: row.get("chunk_id"),
        ordinal: row.get("ordinal"),
        source_hash: row.get("source_hash"),
        text: row.get("text"),
        source_path: row.get("source_path"),
        metadata: row
            .get::<Option<Value>, _>("metadata")
            .unwrap_or(Value::Null),
    }
}

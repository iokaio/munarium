// SPDX-License-Identifier: Apache-2.0
//! Versions that hold passages only for the documents that changed.
//!
//! A new version of a large collection names an older, complete version as its
//! base (migration 0154). It writes passages for new and changed documents and
//! lists every document whose passages in the base do not belong to it. Each
//! reader of `collection_chunks` reads the rows of both versions with these two
//! conditions:
//!
//! ```sql
//! c.index_version_id = ANY(ARRAY[$version, (SELECT passage_base($1, $version))])
//! AND NOT EXISTS (
//!     SELECT FROM index_version_replaced r
//!      WHERE r.tenant_id = $1 AND r.index_version_id = $version
//!        AND r.source_id = c.source_id AND c.index_version_id <> $version)
//! ```
//!
//! Keep `passage_base` in its own subquery. PostgreSQL then asks for the base
//! once for each statement. A bare call in the condition runs once for every
//! passage that an index of words or vectors finds.
//!
//! The planner does not know the result of that subquery and expects few rows
//! of the base. That suits a statement which reads all passages of a version
//! or a few by their ids. A search binds the list of both versions instead
//! (`c.index_version_id = ANY($versions)`), from the read that chose the
//! version. Otherwise PostgreSQL reads a large base as a whole and does not
//! use the index of the vectors.
//!
//! Keep `NOT EXISTS` free of an `OR` in a statement that reads many passages.
//! PostgreSQL then joins the list of documents once. `NOT IN` compares each
//! passage with the whole list when the list is too long for its memory.
use crate::{storage_err, PgRetrieval};
use munarium_core::{KernelError, Result};
use serde_json::Value;
use sqlx::{PgConnection, Postgres, Row, Transaction};
use std::collections::HashSet;

/// Passages from which a new version stores only its changes, unless the
/// operator sets another number.
pub const DEFAULT_CHANGED_ROWS_FROM: u64 = 500_000;

/// More changes than this share make the next version a complete one. 30 is an
/// estimate and not measured: a search also finds the replaced passages of the
/// base and drops them, so a base costs more the less of it still counts. The
/// share limits nobody, because both forms give the same answers.
/// `MUNARIUM_INDEX_CHANGED_ROWS_FROM` decides whether versions have a base.
const MAX_CHANGED_PERCENT: i64 = 30;

/// Read `MUNARIUM_INDEX_CHANGED_ROWS_FROM`. Unset gives the default and `off`
/// gives every version all its passages.
pub fn changed_rows_from(raw: Option<&str>) -> Result<Option<u64>> {
    match raw.map(str::trim) {
        None | Some("") => Ok(Some(DEFAULT_CHANGED_ROWS_FROM)),
        Some("off") => Ok(None),
        Some(value) => match value.parse::<u64>() {
            Ok(n) if n > 0 => Ok(Some(n)),
            _ => Err(KernelError::InvalidInput(format!(
                "MUNARIUM_INDEX_CHANGED_ROWS_FROM is {value:?}. Use a positive number of \
                 passages or off"
            ))),
        },
    }
}

/// Whether equal documents give equal passages in both versions. A manifest
/// that does not record a member proves nothing.
fn same_recipe(new: &Value, base: &Value) -> bool {
    ["chunker", "extractors", "embedder", "max_chars"]
        .iter()
        .all(|member| !new[*member].is_null() && new[*member] == base[*member])
        && new["extraction_profile_sha256"] == base["extraction_profile_sha256"]
        && new["semantic"].is_null()
        && base["semantic"].is_null()
}

impl PgRetrieval {
    /// Let builds store only changed documents from `passages` on. Every Server
    /// that reads the database must know bases.
    pub fn with_changed_rows_from(mut self, passages: Option<u64>) -> Self {
        self.changed_rows_from = passages;
        self
    }

    /// Give the new `version` a base, if that is worthwhile, and return the
    /// documents whose passages it reads from there. The caller has recorded
    /// the sources of the version in the same transaction. The base cannot be
    /// retired before this transaction ends.
    pub(crate) async fn adopt_base(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        collection: &str,
        version: &str,
        manifest: &Value,
    ) -> Result<HashSet<String>> {
        let none = HashSet::new();
        let Some(from) = self.changed_rows_from else {
            return Ok(none);
        };
        let Some(base) = sqlx::query(
            "SELECT m.id, m.manifest FROM index_versions v
               LEFT JOIN index_version_bases b
                 ON b.tenant_id = v.tenant_id AND b.index_version_id = v.id
               JOIN index_versions m
                 ON m.tenant_id = v.tenant_id
                AND m.id = COALESCE(b.base_index_version_id, v.id)
              WHERE v.tenant_id = $1 AND v.collection_id = $2 AND v.active AND v.id <> $3
                FOR KEY SHARE OF m",
        )
        .bind(&self.tenant_id)
        .bind(collection)
        .bind(version)
        .fetch_optional(&mut **tx)
        .await
        .map_err(storage_err)?
        else {
            return Ok(none);
        };
        if !same_recipe(manifest, &base.get("manifest")) {
            return Ok(none);
        }
        let base: String = base.get("id");
        // The completion mark of the word statistics. It counts the passages
        // and goes away when the version is retired. A base with a denied
        // document is replaced, so that its rows can go.
        let passages: Option<i64> = sqlx::query_scalar(
            "SELECT f.nchunks::bigint FROM index_lexeme_frequency f
              WHERE f.tenant_id = $1 AND f.collection_id = $2 AND f.index_version_id = $3
                AND f.lexeme = ''
                AND NOT EXISTS (
                    SELECT FROM index_filter_sources s JOIN source_retention r
                      ON r.tenant_id = $1 AND r.source_id = s.source_id AND r.denied
                     WHERE s.tenant_id = $1 AND s.index_version_id = $3)",
        )
        .bind(&self.tenant_id)
        .bind(collection)
        .bind(&base)
        .fetch_optional(&mut **tx)
        .await
        .map_err(storage_err)?;
        let Some(passages) = passages.filter(|n| u64::try_from(*n).is_ok_and(|n| n >= from)) else {
            return Ok(none);
        };
        // A document without passages, or one that was read only in part, is
        // read again. Each build before gave it that chance too.
        let unchanged: Vec<String> = sqlx::query_scalar(
            "SELECT n.source_id
               FROM index_filter_sources n
               JOIN index_filter_sources o
                 ON o.tenant_id = $1 AND o.index_version_id = $4 AND o.source_id = n.source_id
              WHERE n.tenant_id = $1 AND n.index_version_id = $3
                AND (n.source_path, n.media_type, n.source_hash)
                    IS NOT DISTINCT FROM (o.source_path, o.media_type, o.source_hash)
                AND EXISTS (SELECT FROM collection_chunks c
                             WHERE c.tenant_id = $1 AND c.collection_id = $2
                               AND c.index_version_id = $4 AND c.source_id = n.source_id)
                AND NOT EXISTS (SELECT FROM index_source_outcomes x
                                 WHERE x.tenant_id = $1 AND x.index_version_id = $4
                                   AND x.source_id = n.source_id
                                   AND (x.partial OR x.extraction_gap IS NOT NULL
                                        OR x.extraction_status <> 'ok'))",
        )
        .persistent(munarium_store_pg::session::named())
        .bind(&self.tenant_id)
        .bind(collection)
        .bind(version)
        .bind(&base)
        .fetch_all(&mut **tx)
        .await
        .map_err(storage_err)?;
        let (documents, replaced): (i64, i64) = sqlx::query_as(
            "SELECT (SELECT count(*) FROM index_filter_sources n
                      WHERE n.tenant_id = $1 AND n.index_version_id = $3),
                    (SELECT count(*) FROM collection_chunks c
                      WHERE c.tenant_id = $1 AND c.collection_id = $2
                        AND c.index_version_id = $4
                        AND c.source_id IN (
                            SELECT o.source_id FROM index_filter_sources o
                             WHERE o.tenant_id = $1 AND o.index_version_id = $4
                               AND o.source_id <> ALL($5)))",
        )
        .persistent(munarium_store_pg::session::named())
        .bind(&self.tenant_id)
        .bind(collection)
        .bind(version)
        .bind(&base)
        .bind(&unchanged)
        .fetch_one(&mut **tx)
        .await
        .map_err(storage_err)?;
        let changed = documents - unchanged.len() as i64;
        if changed * 100 > documents * MAX_CHANGED_PERCENT
            || replaced * 100 > passages * MAX_CHANGED_PERCENT
        {
            return Ok(none);
        }
        sqlx::query(
            "INSERT INTO index_version_bases (tenant_id, index_version_id, base_index_version_id)
             VALUES ($1, $2, $3)",
        )
        .bind(&self.tenant_id)
        .bind(version)
        .bind(&base)
        .execute(&mut **tx)
        .await
        .map_err(storage_err)?;
        sqlx::query(
            "INSERT INTO index_version_replaced (tenant_id, index_version_id, source_id)
             SELECT DISTINCT $1, $2, s.source_id FROM index_filter_sources s
              WHERE s.tenant_id = $1 AND s.index_version_id IN ($2, $3)
                AND s.source_id <> ALL($4)",
        )
        .bind(&self.tenant_id)
        .bind(version)
        .bind(&base)
        .bind(&unchanged)
        .execute(&mut **tx)
        .await
        .map_err(storage_err)?;
        tracing::info!(
            collection,
            version,
            %base,
            unchanged = unchanged.len(),
            changed,
            "this version stores the passages of changed documents only"
        );
        Ok(unchanged.into_iter().collect())
    }

    /// Give `version` the passages that it reads from its base, and end the
    /// dependence. A repeated build does this if it may not store changes.
    pub(crate) async fn complete_rows(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        collection: &str,
        version: &str,
    ) -> Result<()> {
        if self.changed_rows_from.is_some() {
            return Ok(());
        }
        let base: Option<String> = sqlx::query_scalar(
            "SELECT b.base_index_version_id FROM index_version_bases b
              WHERE b.tenant_id = $1 AND b.index_version_id = $2 FOR UPDATE",
        )
        .bind(&self.tenant_id)
        .bind(version)
        .fetch_optional(&mut **tx)
        .await
        .map_err(storage_err)?;
        let Some(base) = base else { return Ok(()) };
        sqlx::query(
            "INSERT INTO chunk_provenance
                 (tenant_id, index_version_id, chunk_id, source_path, metadata)
             SELECT $1, $3, p.chunk_id, p.source_path, p.metadata
               FROM collection_chunks c
               JOIN chunk_provenance p
                 ON p.tenant_id = $1 AND p.index_version_id = $4 AND p.chunk_id = c.chunk_id
              WHERE c.tenant_id = $1 AND c.collection_id = $2 AND c.index_version_id = $4
                AND NOT EXISTS (
                    SELECT FROM index_version_replaced r
                     WHERE r.tenant_id = $1 AND r.index_version_id = $3 AND r.source_id = c.source_id)",
        )
        .persistent(munarium_store_pg::session::named())
        .bind(&self.tenant_id)
        .bind(collection)
        .bind(version)
        .bind(&base)
        .execute(&mut **tx)
        .await
        .map_err(storage_err)?;
        sqlx::query(
            "INSERT INTO collection_chunks
                 (tenant_id, collection_id, index_version_id, chunk_id,
                  source_id, source_hash, ordinal, text, embedding)
             SELECT $1, $2, $3, c.chunk_id, c.source_id, c.source_hash, c.ordinal, c.text,
                    c.embedding
               FROM collection_chunks c
              WHERE c.tenant_id = $1 AND c.collection_id = $2 AND c.index_version_id = $4
                AND NOT EXISTS (
                    SELECT FROM index_version_replaced r
                     WHERE r.tenant_id = $1 AND r.index_version_id = $3 AND r.source_id = c.source_id)",
        )
        .persistent(munarium_store_pg::session::named())
        .bind(&self.tenant_id)
        .bind(collection)
        .bind(version)
        .bind(&base)
        .execute(&mut **tx)
        .await
        .map_err(storage_err)?;
        sqlx::query(
            "DELETE FROM index_version_bases WHERE tenant_id = $1 AND index_version_id = $2",
        )
        .bind(&self.tenant_id)
        .bind(version)
        .execute(&mut **tx)
        .await
        .map_err(storage_err)?;
        Ok(())
    }

    /// The receipts of documents that a build did not read again.
    pub(crate) async fn keep_source_outcomes(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        version: &str,
    ) -> Result<()> {
        sqlx::query(
            "INSERT INTO index_source_outcomes
               (tenant_id, index_version_id, source_id, source_hash, source_path,
                extraction_status, extraction_method, extracted_text_sha256, partial,
                chunk_count, located_count, span_sha256, extraction_gap)
             SELECT $1, $2, x.source_id, x.source_hash, x.source_path,
                    x.extraction_status, x.extraction_method, x.extracted_text_sha256, x.partial,
                    x.chunk_count, x.located_count, x.span_sha256, x.extraction_gap
               FROM index_version_bases b
               JOIN index_source_outcomes x
                 ON x.tenant_id = $1 AND x.index_version_id = b.base_index_version_id
              WHERE b.tenant_id = $1 AND b.index_version_id = $2
                AND NOT EXISTS (
                    SELECT FROM index_version_replaced r
                     WHERE r.tenant_id = $1 AND r.index_version_id = $2 AND r.source_id = x.source_id)",
        )
        .bind(&self.tenant_id)
        .bind(version)
        .execute(&mut **tx)
        .await
        .map_err(storage_err)?;
        Ok(())
    }

    /// Record the document frequencies of a version's words with `ts_stat`:
    /// every word in at least max(2, 1%) of its passages, plus the '' row
    /// that counts the passages and marks completion. Existing rows are kept.
    ///
    /// A version with a base counts its own and the replaced passages and
    /// corrects the numbers of the base, so that it does not read every passage
    /// again. A word below the limit in the base is missing there. If such a word
    /// crosses the limit through changed documents, it can be absent here too.
    ///
    /// `ts_stat` takes its inner query as text, so the ids are embedded as
    /// escaped literals. They are internal identifiers, never caller input.
    pub(crate) async fn record_lexeme_frequency_in(
        &self,
        db: &mut PgConnection,
        collection: &str,
        version: &str,
    ) -> Result<()> {
        let base: Option<String> = sqlx::query_scalar(
            "SELECT b.base_index_version_id FROM index_version_bases b
              WHERE b.tenant_id = $1 AND b.index_version_id = $2
                AND EXISTS (SELECT FROM index_lexeme_frequency f
                             WHERE f.tenant_id = $1 AND f.collection_id = $3
                               AND f.index_version_id = b.base_index_version_id
                               AND f.lexeme = '')",
        )
        .bind(&self.tenant_id)
        .bind(version)
        .bind(collection)
        .fetch_optional(&mut *db)
        .await
        .map_err(storage_err)?;
        let literal = |value: &str| value.replace('\'', "''");
        let (tenant, col, own) = (
            literal(&self.tenant_id),
            literal(collection),
            literal(version),
        );
        let Some(base) = base else {
            let passages = format!(
                "SELECT c.ts FROM collection_chunks c
                  WHERE c.tenant_id = '{tenant}' AND c.collection_id = '{col}'
                    AND c.index_version_id = ANY(ARRAY['{own}', (SELECT passage_base('{tenant}', '{own}'))])
                    AND NOT EXISTS (
                        SELECT FROM index_version_replaced r
                         WHERE r.tenant_id = '{tenant}' AND r.index_version_id = '{own}' AND r.source_id = c.source_id
                           AND c.index_version_id <> '{own}')"
            );
            sqlx::query(
                "WITH total AS (
                        SELECT count(*)::int AS n FROM collection_chunks c
                         WHERE c.tenant_id = $1 AND c.collection_id = $2
                           AND c.index_version_id = ANY(ARRAY[$3, (SELECT passage_base($1, $3))])
                           AND NOT EXISTS (
                               SELECT FROM index_version_replaced r
                                WHERE r.tenant_id = $1 AND r.index_version_id = $3 AND r.source_id = c.source_id
                                  AND c.index_version_id <> $3)
                     ), inserted AS (
                        INSERT INTO index_lexeme_frequency
                            (tenant_id, collection_id, index_version_id, lexeme, ndoc, nchunks)
                        SELECT $1, $2, $3, s.word, s.ndoc, total.n
                          FROM ts_stat($4::text) AS s, total
                         WHERE s.ndoc >= GREATEST(2, total.n / 100)
                        ON CONFLICT DO NOTHING
                     )
                     INSERT INTO index_lexeme_frequency
                         (tenant_id, collection_id, index_version_id, lexeme, ndoc, nchunks)
                     SELECT $1, $2, $3, '', 0, total.n FROM total
                     ON CONFLICT DO NOTHING",
            )
            .persistent(munarium_store_pg::session::named())
            .bind(&self.tenant_id)
            .bind(collection)
            .bind(version)
            .bind(passages)
            .execute(db)
            .await
            .map_err(storage_err)?;
            return Ok(());
        };
        let added = format!(
            "SELECT c.ts FROM collection_chunks c
              WHERE c.tenant_id = '{tenant}' AND c.collection_id = '{col}'
                AND c.index_version_id = '{own}'"
        );
        let removed = format!(
            "SELECT c.ts FROM collection_chunks c
              WHERE c.tenant_id = '{tenant}' AND c.collection_id = '{col}'
                AND c.index_version_id = '{}'
                AND c.source_id IN (
                    SELECT r.source_id FROM index_version_replaced r
                     WHERE r.tenant_id = '{tenant}' AND r.index_version_id = '{own}')",
            literal(&base)
        );
        sqlx::query(
            "WITH total AS (
                    SELECT f.nchunks
                         + (SELECT count(*)::int FROM collection_chunks c
                             WHERE c.tenant_id = $1 AND c.collection_id = $2
                               AND c.index_version_id = $3)
                         - (SELECT count(*)::int FROM collection_chunks c
                             WHERE c.tenant_id = $1 AND c.collection_id = $2
                               AND c.index_version_id = $4
                               AND c.source_id IN (
                                   SELECT r.source_id FROM index_version_replaced r
                                    WHERE r.tenant_id = $1 AND r.index_version_id = $3)) AS n
                      FROM index_lexeme_frequency f
                     WHERE f.tenant_id = $1 AND f.collection_id = $2
                       AND f.index_version_id = $4 AND f.lexeme = ''
                 ), counted AS (
                    SELECT word, sum(ndoc)::int AS ndoc FROM (
                        SELECT f.lexeme AS word, f.ndoc FROM index_lexeme_frequency f
                         WHERE f.tenant_id = $1 AND f.collection_id = $2
                           AND f.index_version_id = $4 AND f.lexeme <> ''
                        UNION ALL SELECT word, ndoc FROM ts_stat($5::text)
                        UNION ALL SELECT word, -ndoc FROM ts_stat($6::text)) parts
                     GROUP BY word
                 ), inserted AS (
                    INSERT INTO index_lexeme_frequency
                        (tenant_id, collection_id, index_version_id, lexeme, ndoc, nchunks)
                    SELECT $1, $2, $3, counted.word, counted.ndoc, total.n
                      FROM counted, total
                     WHERE counted.ndoc >= GREATEST(2, total.n / 100)
                    ON CONFLICT DO NOTHING
                 )
                 INSERT INTO index_lexeme_frequency
                     (tenant_id, collection_id, index_version_id, lexeme, ndoc, nchunks)
                 SELECT $1, $2, $3, '', 0, total.n FROM total
                 ON CONFLICT DO NOTHING",
        )
        .persistent(munarium_store_pg::session::named())
        .bind(&self.tenant_id)
        .bind(collection)
        .bind(version)
        .bind(&base)
        .bind(added)
        .bind(removed)
        .execute(db)
        .await
        .map_err(storage_err)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_setting_takes_a_positive_number_or_off() {
        assert_eq!(
            changed_rows_from(None).unwrap(),
            Some(DEFAULT_CHANGED_ROWS_FROM)
        );
        assert_eq!(changed_rows_from(Some("off")).unwrap(), None);
        assert_eq!(changed_rows_from(Some(" 7 ")).unwrap(), Some(7));
        for wrong in ["0", "-1", "many", "1.5"] {
            let refused = changed_rows_from(Some(wrong)).unwrap_err().to_string();
            assert!(
                refused.contains("MUNARIUM_INDEX_CHANGED_ROWS_FROM"),
                "{refused}"
            );
        }
    }

    #[test]
    fn another_recipe_or_a_missing_member_gives_no_base() {
        let recipe = json!({"chunker": "a", "extractors": "b", "embedder": {"dims": 256},
                            "max_chars": 500, "source_set": ["1"]});
        let mut other = recipe.clone();
        other["source_set"] = json!(["2"]);
        assert!(same_recipe(&recipe, &other));
        for (member, value) in [
            ("max_chars", json!(400)),
            ("extractors", Value::Null),
            ("extraction_profile_sha256", json!("x")),
            ("semantic", json!({})),
        ] {
            let mut other = recipe.clone();
            other[member] = value;
            assert!(!same_recipe(&recipe, &other), "{member}");
        }
    }
}

// SPDX-License-Identifier: Apache-2.0
//! Derived phrase rows. The JSON and its revision always win.
use super::{invalid, storage, AppState, KernelError, Result, Vocabulary};
use munarium_core::retrieval::QueryExpansionRule;
use munarium_retrieval::word_tokens;
use sqlx::{PgConnection, Postgres, Transaction};
use std::collections::{BTreeSet, HashSet};

pub(super) async fn lock_active(
    db: &mut PgConnection,
    tenant: &str,
    collection: &str,
) -> Result<()> {
    let active: Option<String> =
        sqlx::query_scalar("SELECT status FROM collections WHERE tenant_id=$1 AND id=$2 FOR SHARE")
            .bind(tenant)
            .bind(collection)
            .fetch_optional(db)
            .await
            .map_err(storage)?;
    if active.as_deref() != Some("active") {
        return Err(KernelError::NotFound {
            kind: "collection",
            id: collection.to_owned(),
        });
    }
    Ok(())
}

/// The document trigger removes previous rows. During repair, remove any
/// surviving rows explicitly. Publish completeness only after the last batch.
pub(super) async fn build(
    db: &mut PgConnection,
    tenant: &str,
    collection: &str,
    revision: i64,
    doc: &Vocabulary,
) -> Result<i64> {
    const BATCH: usize = 128;
    let mut lengths = 0_i64;
    for (batch, groups) in doc.groups.chunks(BATCH).enumerate() {
        let mut keys = Vec::new();
        let mut phrases = Vec::new();
        let mut group_nos = Vec::new();
        let mut phrase_nos = Vec::new();
        for (i, group) in groups.iter().enumerate() {
            for (j, phrase) in group.iter().enumerate() {
                let words = word_tokens(phrase);
                // At most 60 words fit in 120 characters with separators.
                if doc.enabled && !words.is_empty() {
                    lengths |= 1_i64
                        .checked_shl((words.len() - 1) as u32)
                        .ok_or_else(|| invalid("invalid stored vocabulary phrase length"))?;
                }
                keys.push(words.join(" "));
                phrases.push(phrase.as_str());
                group_nos.push((batch * BATCH + i) as i32);
                phrase_nos.push(j as i32);
            }
        }
        sqlx::query(
            "INSERT INTO vocabulary_phrases
              (tenant_id,collection_id,revision,group_no,phrase_no,phrase,word_key)
              SELECT $1,$2,$3,* FROM unnest($4::int[],$5::int[],$6::text[],$7::text[])",
        )
        .bind(tenant)
        .bind(collection)
        .bind(revision)
        .bind(group_nos)
        .bind(phrase_nos)
        .bind(phrases)
        .bind(keys)
        .execute(&mut *db)
        .await
        .map_err(storage)?;
    }
    sqlx::query(
        "UPDATE collection_vocabularies SET indexed_revision=$3,indexed_lengths=$4
                WHERE tenant_id=$1 AND collection_id=$2 AND revision=$3",
    )
    .bind(tenant)
    .bind(collection)
    .bind(revision)
    .bind(lengths)
    .execute(db)
    .await
    .map_err(storage)?;
    Ok(lengths)
}

type Metadata = (i64, Option<i64>, Option<i64>);

/// Pin the collection, document metadata and later phrase reads to the same
/// snapshot. A writer can publish or retire the vocabulary without waiting.
pub(super) async fn pin<'a>(
    pool: &'a sqlx::PgPool,
    tenant: &str,
    collection: &str,
) -> Result<(Transaction<'a, Postgres>, i64, i64)> {
    // A legacy writer could invalidate the marker again after repair. Bound
    // retries and fail explicitly rather than treating missing terms as empty.
    for attempt in 0..=2 {
        let mut tx = pool
            .begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY")
            .await
            .map_err(storage)?;
        let (rev, indexed, lengths): Metadata = sqlx::query_as(
            "SELECT COALESCE(v.revision,0),v.indexed_revision,v.indexed_lengths
             FROM collections c LEFT JOIN collection_vocabularies v
               ON v.tenant_id=c.tenant_id AND v.collection_id=c.id
             WHERE c.tenant_id=$1 AND c.id=$2 AND c.status='active'",
        )
        .bind(tenant)
        .bind(collection)
        .fetch_optional(&mut *tx)
        .await
        .map_err(storage)?
        .ok_or_else(|| KernelError::NotFound {
            kind: "collection",
            id: collection.to_owned(),
        })?;
        if rev == 0 {
            return Ok((tx, 0, 0));
        }
        if let Some(mask) = lengths.filter(|_| indexed == Some(rev)) {
            return Ok((tx, rev, mask));
        }
        tx.rollback().await.map_err(storage)?;
        if attempt < 2 {
            repair(pool, tenant, collection).await?;
        }
    }
    Err(invalid("vocabulary changed during repair"))
}

/// Recheck under the same locks as a save. A concurrent repair or a newer
/// writer may already have published a complete index.
async fn repair(pool: &sqlx::PgPool, tenant: &str, collection: &str) -> Result<()> {
    let mut tx = pool.begin().await.map_err(storage)?;
    lock_active(&mut tx, tenant, collection).await?;
    let row: Option<Metadata> = sqlx::query_as(
        "SELECT revision,indexed_revision,indexed_lengths FROM collection_vocabularies
         WHERE tenant_id=$1 AND collection_id=$2 FOR UPDATE",
    )
    .bind(tenant)
    .bind(collection)
    .fetch_optional(&mut *tx)
    .await
    .map_err(storage)?;
    if let Some((rev, _, _)) =
        row.filter(|(rev, indexed, lengths)| *indexed != Some(*rev) || lengths.is_none())
    {
        let value: sqlx::types::Json<Vocabulary> = sqlx::query_scalar(
            "SELECT vocabulary FROM collection_vocabularies
             WHERE tenant_id=$1 AND collection_id=$2",
        )
        .bind(tenant)
        .bind(collection)
        .fetch_one(&mut *tx)
        .await
        .map_err(storage)?;
        sqlx::query("DELETE FROM vocabulary_phrases WHERE tenant_id=$1 AND collection_id=$2")
            .bind(tenant)
            .bind(collection)
            .execute(&mut *tx)
            .await
            .map_err(storage)?;
        build(&mut tx, tenant, collection, rev, &value).await?;
    }
    tx.commit().await.map_err(storage)
}

async fn group_ids(
    db: &mut PgConnection,
    tenant: &str,
    collection: &str,
    rev: i64,
    mut lengths: i64,
    words: &[String],
) -> Result<BTreeSet<i32>> {
    let mut ids = BTreeSet::new();
    // Bound work by the number of question words times the distinct stored
    // lengths. Never build the unbounded set of all question substrings.
    while lengths != 0 {
        let width = lengths.trailing_zeros() as usize + 1;
        lengths &= lengths - 1;
        if width > words.len() {
            break;
        }
        for start in (0..=words.len() - width).step_by(1024) {
            let keys: HashSet<_> = words[start..]
                .windows(width)
                .take(1024)
                // Lowercasing can yield three four-byte scalars per input character.
                .filter(|window| {
                    window.iter().map(String::len).sum::<usize>() <= super::PHRASE_CHARS * 3 * 4
                })
                .map(|window| window.join(" "))
                .collect();
            if keys.is_empty() {
                continue;
            }
            // A single ANY filter can scan the entire revision when estimates
            // are stale. Keep one equality lookup per key in the lateral subquery.
            let matched: Vec<i32> = sqlx::query_scalar(
                "SELECT DISTINCT group_no FROM unnest($4::text[]) AS k(word)
                 CROSS JOIN LATERAL (
                     SELECT group_no FROM vocabulary_phrases
                     WHERE tenant_id=$1 AND collection_id=$2 AND revision=$3
                       AND word_key COLLATE \"C\" = k.word OFFSET 0
                 ) AS matches",
            )
            .bind(tenant)
            .bind(collection)
            .bind(rev)
            .bind(keys.into_iter().collect::<Vec<_>>())
            .fetch_all(&mut *db)
            .await
            .map_err(storage)?;
            ids.extend(matched);
        }
    }
    Ok(ids)
}

/// One budget per question. Sessions share the deduplication set because they
/// combine all rules. Governed queries prepare a separate query for each pool.
pub(crate) struct Expansion {
    words: Vec<String>,
    seen: HashSet<String>,
    remaining: usize,
    pub(crate) truncated: bool,
}

impl Expansion {
    pub(crate) fn new(query: &str) -> Self {
        let words = word_tokens(query);
        Self {
            seen: words.iter().cloned().collect(),
            words,
            remaining: munarium_limits::Limit::VocabularyAdditions.max() as usize,
            truncated: false,
        }
    }

    pub(crate) fn separate_pool(&mut self) {
        self.seen = self.words.iter().cloned().collect();
    }

    pub(crate) async fn rules(
        &mut self,
        state: &AppState,
        tenant: &str,
        collection: &str,
    ) -> Result<(i64, Vec<QueryExpansionRule>)> {
        state
            .retrieval_for(tenant)?
            .assert_scope_readable("collection", collection)
            .await?;
        self.pinned_rules(state, tenant, collection).await
    }

    /// The same rules when the decision statement of this request has read the
    /// retention of the collection and the revisions of its vocabulary. Only
    /// phrases need the transaction that pins them to their revision.
    pub(crate) async fn decided_rules(
        &mut self,
        state: &AppState,
        tenant: &str,
        decided: &munarium_retrieval::decisions::CollectionDecision,
    ) -> Result<(i64, Vec<QueryExpansionRule>)> {
        decided.index.assert_scope_readable()?;
        if decided.info.status != "active" {
            return Err(KernelError::NotFound {
                kind: "collection",
                id: decided.info.id.clone(),
            });
        }
        if decided.vocabulary.has_no_phrases() {
            return Ok((decided.vocabulary.revision, Vec::new()));
        }
        self.pinned_rules(state, tenant, &decided.info.id).await
    }

    async fn pinned_rules(
        &mut self,
        state: &AppState,
        tenant: &str,
        collection: &str,
    ) -> Result<(i64, Vec<QueryExpansionRule>)> {
        let (mut tx, rev, lengths) =
            pin(crate::runbooks_api::pool(state)?, tenant, collection).await?;
        let mut rules = Vec::new();
        if lengths != 0 && !self.truncated {
            let ids: Vec<_> = group_ids(&mut tx, tenant, collection, rev, lengths, &self.words)
                .await?
                .into_iter()
                .collect();
            'batches: for chunk in ids.chunks(64) {
                let groups: Vec<Vec<String>> = sqlx::query_scalar(
                    "SELECT (SELECT array_agg(phrase ORDER BY phrase_no)
                              FROM vocabulary_phrases
                              WHERE tenant_id=$1 AND collection_id=$2 AND revision=$3 AND group_no=g.id)
                     FROM unnest($4::int[]) AS g(id) ORDER BY g.id",
                )
                .bind(tenant)
                .bind(collection)
                .bind(rev)
                .bind(chunk)
                .fetch_all(&mut *tx)
                .await
                .map_err(storage)?;
                for group in groups {
                    let mut add_terms = Vec::new();
                    for term in &group {
                        if self.seen.insert(term.to_lowercase()) {
                            if self.remaining == 0 {
                                self.truncated = true;
                                state
                                    .metrics
                                    .inc("munarium_vocabulary_truncations_total", String::new());
                                break;
                            }
                            self.remaining -= 1;
                            add_terms.push(term.clone());
                        }
                    }
                    if !add_terms.is_empty() {
                        rules.push(QueryExpansionRule {
                            when_any: group,
                            add_terms,
                        });
                    }
                    if self.truncated {
                        break 'batches;
                    }
                }
            }
        }
        tx.commit().await.map_err(storage)?;
        Ok((rev, rules))
    }
}

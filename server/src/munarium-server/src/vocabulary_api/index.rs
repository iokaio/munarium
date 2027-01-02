// SPDX-License-Identifier: Apache-2.0
//! Derived phrase rows. The JSON and its revision always win.
use super::{invalid, of, storage, AppState, KernelError, Result, Vocabulary};
use munarium_core::retrieval::QueryExpansionRule;
use munarium_retrieval::word_tokens;
use munarium_store_pg::{reports, vocabularies::Phrases};
use sqlx::{PgConnection, Postgres, Transaction};
use std::collections::{BTreeSet, HashSet};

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
    let vocabulary = of(tenant, collection);
    let mut lengths = 0_i64;
    for (batch, groups) in doc.groups.chunks(BATCH).enumerate() {
        let mut rows = Phrases::default();
        for (i, group) in groups.iter().enumerate() {
            for (j, phrase) in group.iter().enumerate() {
                let words = word_tokens(phrase);
                // At most 60 words fit in 120 characters with separators.
                if doc.enabled && !words.is_empty() {
                    lengths |= 1_i64
                        .checked_shl((words.len() - 1) as u32)
                        .ok_or_else(|| invalid("invalid stored vocabulary phrase length"))?;
                }
                rows.words.push(words.join(" "));
                rows.phrases.push(phrase.as_str());
                rows.groups.push((batch * BATCH + i) as i32);
                rows.positions.push(j as i32);
            }
        }
        vocabulary.add_phrases(db, revision, rows).await?;
    }
    vocabulary.publish_index(db, revision, lengths).await?;
    Ok(lengths)
}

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
        let mut tx = reports::read_only(pool).await?;
        let (rev, indexed, lengths) =
            of(tenant, collection)
                .index(&mut tx)
                .await?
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
    let vocabulary = of(tenant, collection);
    vocabulary.lock_active(&mut tx).await?;
    let row = vocabulary.lock_index(&mut tx).await?;
    if let Some((rev, _, _)) =
        row.filter(|(rev, indexed, lengths)| *indexed != Some(*rev) || lengths.is_none())
    {
        let value: Vocabulary = vocabulary.document(&mut tx).await?;
        vocabulary.remove_phrases(&mut tx).await?;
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
            let keys: Vec<_> = keys.into_iter().collect();
            let matched = of(tenant, collection).groups_with(db, rev, &keys).await?;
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
                let groups = of(tenant, collection).groups(&mut tx, rev, chunk).await?;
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

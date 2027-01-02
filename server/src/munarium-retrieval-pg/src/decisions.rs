// SPDX-License-Identifier: Apache-2.0
//! The decisions of one search, read in one statement: whether the token is
//! withdrawn, which collection a reference names, whether a retention decision
//! withholds it, which index version answers, and the revisions of its
//! vocabulary and its inference binding.
//!
//! One statement reads under one snapshot of the primary. Nothing here is kept
//! for a later request, and nothing here refuses: the caller evaluates the
//! decisions in the order in which it read them one at a time before. Checks
//! of the documents in a result run after the data and are not part of this.
use crate::{collections::row_to_info, storage_err, PgRetrieval};
use munarium_core::{retrieval::CollectionInfo, KernelError, Result};
use munarium_store_pg::search_deadline::reader;
use sqlx::Row;

/// What one search asks for. `token` is the identifier to look up, `None` when
/// this request needs no look-up. `pin` belongs to the first reference.
pub struct SearchQuestion<'a> {
    pub token: Option<&'a str>,
    pub references: &'a [&'a str],
    pub pin: Option<&'a str>,
}

pub struct SearchDecisions {
    /// The token has a record and the record is withdrawn. A token without a
    /// record is not withdrawn.
    pub token_withdrawn: bool,
    /// For each reference the collections it names: the one with that id
    /// first, then the one with that name.
    pub collections: Vec<Vec<CollectionDecision>>,
}

#[derive(Clone)]
pub struct CollectionDecision {
    pub info: CollectionInfo,
    pub index: IndexDecision,
    pub vocabulary: VocabularyState,
    /// The row of the inference binding as JSON.
    pub binding: Option<serde_json::Value>,
}

/// The stored revision of a vocabulary, zero without one, and the revision and
/// phrase lengths of its index.
#[derive(Clone, Copy)]
pub struct VocabularyState {
    pub revision: i64,
    pub indexed_revision: Option<i64>,
    pub indexed_lengths: Option<i64>,
}

impl VocabularyState {
    /// The index of the phrases is complete and holds none.
    pub fn has_no_phrases(&self) -> bool {
        self.revision == 0
            || (self.indexed_revision == Some(self.revision) && self.indexed_lengths == Some(0))
    }
}

/// The index version of a search and the two retention decisions about it.
/// They stay apart: the one for the collection takes the exclusions of the
/// active version and holds without any version, the one for a supplied
/// version takes that version's exclusions and holds only if it exists.
#[derive(Clone)]
pub struct IndexDecision {
    pub(crate) position: Option<munarium_store_pg::position::LogPosition>,
    collection_id: String,
    scope_denied: bool,
    /// The decision for the version this search reads.
    version_denied: bool,
    version: Option<SearchedVersion>,
}

/// The index version that a search reads.
#[derive(Clone)]
pub(crate) struct SearchedVersion {
    pub id: String,
    /// The older version whose passages it reads beside its own.
    base: Option<String>,
    in_parts: bool,
    pub watermark: i64,
    /// Whether a hash read must be exact.
    pub exact_hash: bool,
}

impl SearchedVersion {
    /// From `version_id`, `base_id`, `in_parts`, `watermark_seq` and
    /// `exact_hash`.
    pub fn from_row(row: &sqlx::postgres::PgRow) -> Option<Self> {
        Some(Self {
            id: row.get::<Option<String>, _>("version_id")?,
            base: row.get("base_id"),
            in_parts: row.get("in_parts"),
            watermark: row.get("watermark_seq"),
            exact_hash: row.get("exact_hash"),
        })
    }

    /// Every version whose rows the search reads. Bind this list: the planner
    /// then knows how many rows each version has. See [`crate::changed_rows`].
    /// A version without rows is refused. An empty answer would be wrong.
    pub fn with_passages(&self) -> Result<Vec<String>> {
        if self.in_parts {
            return Err(crate::in_parts::only_in_parts(&self.id));
        }
        Ok(std::iter::once(&self.id)
            .chain(&self.base)
            .cloned()
            .collect())
    }
}

impl IndexDecision {
    /// As `PgRetrieval::assert_scope_readable` for the collection.
    pub fn assert_scope_readable(&self) -> Result<()> {
        readable(self.scope_denied)
    }

    /// The retention decision that applies to this search. A supplied version
    /// that does not exist passes, and [`Self::resolve`] then refuses it.
    pub fn assert_readable(&self) -> Result<()> {
        readable(self.version_denied)
    }

    /// The version, its watermark and whether a hash read must be exact, with
    /// the refusals of a separate read of the version.
    pub fn resolve(&self) -> Result<(&str, i64, bool)> {
        self.version()
            .map(|version| (version.id.as_str(), version.watermark, version.exact_hash))
    }

    pub(crate) fn version(&self) -> Result<&SearchedVersion> {
        self.assert_readable()?;
        self.version.as_ref().ok_or_else(|| KernelError::NotFound {
            kind: "index",
            id: self.collection_id.clone(),
        })
    }
}

fn readable(denied: bool) -> Result<()> {
    if denied {
        return Err(munarium_store_pg::source_retention::denied());
    }
    Ok(())
}

impl PgRetrieval {
    pub async fn search_decisions(&self, ask: SearchQuestion<'_>) -> Result<SearchDecisions> {
        // Each join finds its row by a unique key, so a collection yields one
        // row. `exact_hash` is set for every supplied version, and for the
        // active one only when a rollback restored it.
        const DECISION: &str = "SELECT asked.position,
                    COALESCE((SELECT revoked_at IS NOT NULL FROM access_tokens
                               WHERE tenant_id = $1 AND jti = $2), false) AS token_withdrawn,
                    c.id IS NOT NULL AS found,
                    c.id, c.name, c.shape_ref, c.access_level, c.compartments, c.status,
                    c.description, c.created_at::text AS created_at_text,
                    c.id IS NOT NULL AND collection_retention_denied(
                        $1, c.id, active.manifest->'retention_exclusions') AS scope_denied,
                    CASE WHEN $4::text IS NULL THEN active.id ELSE pinned.id END AS version_id,
                    CASE WHEN $4::text IS NULL THEN active.watermark_seq
                         ELSE pinned.watermark_seq END AS watermark_seq,
                    $4::text IS NOT NULL OR COALESCE(b.state = 'rolled_back'
                        AND b.prior_index_id = active.id, false) AS exact_hash,
                    passage_base($1, CASE WHEN $4::text IS NULL THEN active.id
                                          ELSE pinned.id END) AS base_id,
                    EXISTS (SELECT FROM index_passage_places p
                             WHERE p.tenant_id = $1
                               AND p.index_version_id = CASE WHEN $4::text IS NULL
                                       THEN active.id ELSE pinned.id END) AS in_parts,
                    pinned.id IS NOT NULL AND collection_retention_denied(
                        $1, c.id, pinned.manifest->'retention_exclusions') AS pinned_denied,
                    COALESCE(v.revision, 0) AS vocabulary_revision,
                    v.indexed_revision, v.indexed_lengths,
                    to_jsonb(b) AS binding
               FROM unnest($3::text[]) WITH ORDINALITY AS asked(reference, position)
               LEFT JOIN LATERAL (
                    SELECT 0 AS preference, by_id.* FROM collections by_id
                     WHERE by_id.tenant_id = $1 AND by_id.id = asked.reference
                    UNION ALL
                    SELECT 1, by_name.* FROM collections by_name
                     WHERE by_name.tenant_id = $1 AND by_name.name = asked.reference
               ) c ON true
               LEFT JOIN index_versions active
                 ON active.tenant_id = $1 AND active.collection_id = c.id AND active.active
               LEFT JOIN index_versions pinned
                 ON pinned.tenant_id = $1 AND pinned.id = $4 AND pinned.collection_id = c.id
                AND asked.position = 1
               LEFT JOIN collection_vocabularies v
                 ON v.tenant_id = $1 AND v.collection_id = c.id
               LEFT JOIN collection_inference_bindings b
                 ON b.tenant_id = $1 AND b.collection_id = c.id
              ORDER BY asked.position, c.preference";
        let decide = async |sql: &str| {
            sqlx::query(sql)
                .bind(&self.tenant_id)
                .bind(ask.token)
                .bind(ask.references)
                .bind(ask.pin)
                .fetch_all(&mut *reader(&self.pool).await?)
                .await
        };
        let (rows, position) = if let Some(reads) = self.replicas.as_ref().filter(|r| r.enabled()) {
            static WITH_POSITION: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
                DECISION.replacen(
                    "SELECT asked.position,",
                    &format!(
                        "SELECT asked.position, {},",
                        munarium_store_pg::position::ADMISSION
                    ),
                    1,
                )
            });
            match decide(&WITH_POSITION).await {
                Ok(rows) => {
                    let position = rows.first().and_then(|row| reads.position(row));
                    (rows, position)
                }
                Err(e) if munarium_store_pg::position::proof_unavailable(&e) => {
                    // An optional WAL function may be unavailable. Never
                    // reuse any partial result of the failed decision.
                    reads.disable();
                    (decide(DECISION).await.map_err(storage_err)?, None)
                }
                Err(e) => return Err(storage_err(e)),
            }
        } else {
            (decide(DECISION).await.map_err(storage_err)?, None)
        };
        // Each reference has a row, found or not. Without any reference there is
        // no row, and the token is then not decided.
        if rows.is_empty() && ask.token.is_some() {
            return Err(KernelError::Storage(
                "the decisions of the request were not read".into(),
            ));
        }
        let mut decisions = SearchDecisions {
            token_withdrawn: false,
            collections: ask.references.iter().map(|_| Vec::new()).collect(),
        };
        for row in &rows {
            decisions.token_withdrawn = row.get("token_withdrawn");
            if !row.get::<bool, _>("found") {
                continue;
            }
            let info = row_to_info(row);
            let scope_denied = row.get("scope_denied");
            decisions.collections[row.get::<i64, _>("position") as usize - 1].push(
                CollectionDecision {
                    index: IndexDecision {
                        position: position.clone(),
                        collection_id: info.id.clone(),
                        scope_denied,
                        // The active version has the decision of its collection.
                        version_denied: match ask.pin {
                            Some(_) => row.get("pinned_denied"),
                            None => scope_denied,
                        },
                        version: SearchedVersion::from_row(row),
                    },
                    info,
                    vocabulary: VocabularyState {
                        revision: row.get("vocabulary_revision"),
                        indexed_revision: row.get("indexed_revision"),
                        indexed_lengths: row.get("indexed_lengths"),
                    },
                    binding: row.get("binding"),
                },
            );
        }
        Ok(decisions)
    }
}

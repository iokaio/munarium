// SPDX-License-Identifier: Apache-2.0
//! Versions whose passages are only in the parts of their index.
//!
//! PostgreSQL keeps one row for each document of such a version, with the
//! number of its passages and a digest over them (migration 0174). A version
//! without an entry in `index_passage_places` has its passages in
//! `collection_chunks`.

use std::collections::{HashMap, HashSet};

use munarium_core::{KernelError, Result};
use serde_json::Value;
use sha2::{Digest as _, Sha256};
use sqlx::{Postgres, Row as _, Transaction};

use crate::{storage_err, PgRetrieval};

/// Read `MUNARIUM_INDEX_PASSAGES_IN_PARTS_FROM`. Unset and `off` keep the
/// passages of every version in PostgreSQL.
pub fn passages_in_parts_from(raw: Option<&str>) -> Result<Option<u64>> {
    match raw.map(str::trim) {
        None | Some("" | "off") => Ok(None),
        Some(value) => match value.parse::<u64>() {
            Ok(n) if n > 0 => Ok(Some(n)),
            _ => Err(KernelError::InvalidInput(format!(
                "MUNARIUM_INDEX_PASSAGES_IN_PARTS_FROM is {value:?}. Use a positive number of \
                 passages or off"
            ))),
        },
    }
}

/// The answer of every path that needs the passages in PostgreSQL.
pub(crate) fn only_in_parts(version: &str) -> KernelError {
    KernelError::DatastoreUnavailable(format!(
        "the passages of index {version} are only in the parts of its index, and this request \
         reads PostgreSQL"
    ))
}

/// What a passage consists of, as a reader gets it.
pub struct WholePassage<'a> {
    pub chunk_id: &'a str,
    pub ordinal: u32,
    pub text_sha256: [u8; 32],
    pub source_hash: &'a str,
    pub source_path: &'a str,
    pub metadata: &'a Value,
    pub embedding: Option<&'a [f32]>,
}

impl WholePassage<'_> {
    /// Equal digests mean equal passages, wherever these are stored.
    pub fn sha256(&self) -> [u8; 32] {
        let mut metadata = self.metadata.clone();
        metadata.sort_all_objects();
        let metadata = metadata.to_string();
        let mut digest = Sha256::new();
        // The length of each member keeps two of them from trading bytes.
        for member in [self.chunk_id, self.source_hash, self.source_path, &metadata] {
            digest.update((member.len() as u64).to_le_bytes());
            digest.update(member);
        }
        digest.update(self.ordinal.to_le_bytes());
        digest.update(self.text_sha256);
        digest.update(
            self.embedding
                .map_or(0, |e| e.len() as u64 + 1)
                .to_le_bytes(),
        );
        for number in self.embedding.into_iter().flatten() {
            digest.update(number.to_le_bytes());
        }
        digest.finalize().into()
    }
}

/// The number of passages of one document and a digest over theirs, in the
/// order of the document.
#[derive(Debug, Clone, Default)]
pub struct PassageDigest {
    passages: i64,
    digest: Sha256,
}

impl PassageDigest {
    pub fn add(&mut self, passage: [u8; 32]) {
        self.digest.update(passage);
        self.passages += 1;
    }

    pub fn passages(&self) -> i64 {
        self.passages
    }

    pub fn sha256(&self) -> Vec<u8> {
        self.digest.clone().finalize().to_vec()
    }
}

/// What a build records of passages that stay out of PostgreSQL.
#[derive(Default)]
pub(crate) struct OnlyInParts {
    pub documents: HashMap<String, PassageDigest>,
    /// See [`PgRetrieval::number_form_lexemes`].
    pub number_forms: HashSet<String>,
}

/// Whether PostgreSQL can find a word like `US4436097` in the text: a letter
/// and at least five digits after it.
pub(crate) fn may_hold_number_form(text: &str) -> bool {
    let (mut letter, mut digits) = (false, 0);
    for c in text.chars() {
        if c.is_ascii_digit() {
            digits += 1;
            if letter && digits == 5 {
                return true;
            }
        } else {
            (letter, digits) = (c.is_alphabetic(), 0);
        }
    }
    false
}

/// Passages of one document that are read, each with its number.
type NumberedDigests = Vec<(u32, [u8; 32])>;

/// What a version records about one document, for a comparison of versions.
#[derive(Debug, Default, PartialEq, sqlx::FromRow)]
pub(crate) struct Recorded {
    pub source_path: String,
    media_type: String,
    pub source_hash: String,
    document_date: Option<String>,
    pub passages: Option<i64>,
    passages_sha256: Option<Vec<u8>>,
}

#[derive(sqlx::FromRow)]
struct RecordedRow {
    source_id: String,
    #[sqlx(flatten)]
    recorded: Recorded,
}

impl PgRetrieval {
    /// Let a queued build of at least `passages` keep them only in the parts of
    /// the index. Every Server that reads the database must know such versions.
    pub fn with_passages_in_parts_from(mut self, passages: Option<u64>) -> Self {
        self.passages_in_parts_from = passages;
        self
    }

    /// See [`Self::with_passages_in_parts_from`].
    pub fn passages_in_parts(&self) -> Option<u64> {
        self.passages_in_parts_from
    }

    /// Whether the passages of `version` are only in the parts of its index.
    pub async fn in_parts(&self, version: &str) -> Result<bool> {
        sqlx::query_scalar(
            "SELECT EXISTS (SELECT FROM index_passage_places
                             WHERE tenant_id = $1 AND index_version_id = $2)",
        )
        .bind(&self.tenant_id)
        .bind(version)
        .fetch_one(self.pool())
        .await
        .map_err(storage_err)
    }

    /// Record that the new `version` has its passages only in parts. The caller
    /// has recorded its documents in the same transaction.
    pub(crate) async fn keep_in_parts(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        collection: &str,
        version: &str,
        OnlyInParts {
            documents,
            number_forms,
        }: &OnlyInParts,
    ) -> Result<()> {
        let (mut ids, mut passages, mut digests) = (Vec::new(), Vec::new(), Vec::new());
        for (id, digest) in documents {
            ids.push(id.as_str());
            passages.push(digest.passages());
            digests.push(digest.sha256());
        }
        let counted = sqlx::query(
            "UPDATE index_filter_sources s
                SET passages = COALESCE(d.passages, 0), passages_sha256 = COALESCE(d.digest, '')
               FROM index_filter_sources own
               LEFT JOIN unnest($3::text[], $4::bigint[], $5::bytea[])
                    AS d(source_id, passages, digest) ON d.source_id = own.source_id
              WHERE own.tenant_id = $1 AND own.index_version_id = $2
                AND s.tenant_id = $1 AND s.index_version_id = $2 AND s.source_id = own.source_id
             RETURNING d.source_id IS NOT NULL",
        )
        .bind(&self.tenant_id)
        .bind(version)
        .bind(&ids)
        .bind(&passages)
        .bind(&digests)
        .fetch_all(&mut **tx)
        .await
        .map_err(storage_err)?;
        let counted = counted.iter().filter(|row| row.get::<bool, _>(0)).count();
        if counted != documents.len() {
            return Err(KernelError::Storage(
                "prepared chunks include an unknown source".into(),
            ));
        }
        sqlx::query(
            "INSERT INTO index_passage_places (tenant_id, index_version_id) VALUES ($1, $2)",
        )
        .bind(&self.tenant_id)
        .bind(version)
        .execute(&mut **tx)
        .await
        .map_err(storage_err)?;
        // The empty word says that the version was searched for such words.
        let words: Vec<&str> = std::iter::once("")
            .chain(number_forms.iter().map(String::as_str))
            .collect();
        sqlx::query(
            "INSERT INTO index_number_lexemes
                 (tenant_id, collection_id, index_version_id, digits, lexeme)
             SELECT $1, $2, $3, regexp_replace(w.word, '[^0-9]', '', 'g'), w.word
               FROM unnest($4::text[]) AS w(word)",
        )
        .bind(&self.tenant_id)
        .bind(collection)
        .bind(version)
        .bind(&words)
        .execute(&mut **tx)
        .await
        .map_err(storage_err)?;
        Ok(())
    }

    /// The words of [`Self::number_form_lexemes`] in passages without rows.
    pub(crate) async fn find_number_forms(
        &self,
        texts: &[String],
        found: &mut HashSet<String>,
    ) -> Result<()> {
        if texts.is_empty() {
            return Ok(());
        }
        let words: Vec<String> = sqlx::query_scalar(
            "SELECT DISTINCT w.lexeme
               FROM unnest($1::text[]) AS t(passage), unnest(to_tsvector('english', t.passage)) AS w
              WHERE w.lexeme ~ '^[a-z]{1,4}[0-9]{5,}$'",
        )
        .bind(texts)
        .fetch_all(self.pool())
        .await
        .map_err(storage_err)?;
        found.extend(words);
        Ok(())
    }

    /// [`Self::changed_documents`] when one of the versions is in parts. The
    /// digest of a document stands for its passages.
    pub(crate) async fn documents_with_other_digest(
        &self,
        collection: &str,
        from: &str,
        to: &str,
    ) -> Result<HashSet<String>> {
        let mut old = self.recorded_documents(collection, from).await?;
        let new = self.recorded_documents(collection, to).await?;
        let mut changed: HashSet<String> = HashSet::new();
        for (id, recorded) in new {
            if old.remove(&id).as_ref() != Some(&recorded) {
                changed.insert(id);
            }
        }
        changed.extend(old.into_keys());
        Ok(changed)
    }

    async fn recorded_documents(
        &self,
        collection: &str,
        version: &str,
    ) -> Result<HashMap<String, Recorded>> {
        let mut documents = self.counted_documents(version).await?;
        // A version of an old release has passages and no record of its
        // documents. Those then count as changed.
        if documents.is_empty() || documents.values().any(|d| d.passages.is_none()) {
            let digests = self.digest_rows(collection, version).await?;
            for (id, recorded) in &mut documents {
                let digest = digests.get(id);
                recorded.passages = Some(digest.map_or(0, PassageDigest::passages));
                recorded.passages_sha256 =
                    Some(digest.map(PassageDigest::sha256).unwrap_or_default());
            }
            for id in digests.into_keys() {
                documents.entry(id).or_default();
            }
        }
        Ok(documents)
    }

    /// The documents of a version as it recorded them.
    pub(crate) async fn counted_documents(
        &self,
        version: &str,
    ) -> Result<HashMap<String, Recorded>> {
        let rows: Vec<RecordedRow> = sqlx::query_as(
            "SELECT source_id, source_path, media_type, source_hash,
                    to_char(document_date, 'YYYY-MM-DD') AS document_date,
                    passages, passages_sha256
               FROM index_filter_sources WHERE tenant_id = $1 AND index_version_id = $2",
        )
        .bind(&self.tenant_id)
        .bind(version)
        .fetch_all(self.pool())
        .await
        .map_err(storage_err)?;
        Ok(rows
            .into_iter()
            .map(|row| (row.source_id, row.recorded))
            .collect())
    }

    /// The digest of each document of a version with its passages in
    /// PostgreSQL. This reads every passage once. A digest covers the hash
    /// vector and no learned one. The embedding space of a semantic index says
    /// what its learned vectors are.
    pub async fn digest_rows(
        &self,
        collection: &str,
        version: &str,
    ) -> Result<HashMap<String, PassageDigest>> {
        let passages = self.passages(collection, version);
        let mut waiting: HashMap<String, (usize, NumberedDigests)> = passages
            .documents()
            .await?
            .into_iter()
            .map(|d| (d.source_id, (d.passages as usize, Vec::new())))
            .collect();
        let changed = || {
            KernelError::Storage(format!(
                "the passages of index {version} changed while they were read"
            ))
        };
        let mut digests = HashMap::with_capacity(waiting.len());
        let mut walk = passages.walk_prepared().await?;
        loop {
            let page = walk.next().await?;
            if page.is_empty() {
                break;
            }
            for chunk in page {
                let (expected, read) = waiting.get_mut(&chunk.source_id).ok_or_else(changed)?;
                let passage = WholePassage {
                    chunk_id: &chunk.chunk_id,
                    ordinal: chunk.ordinal,
                    text_sha256: chunk.text_sha256,
                    source_hash: &chunk.source_hash,
                    source_path: &chunk.source_path,
                    metadata: &chunk.metadata,
                    embedding: chunk.embedding.as_deref(),
                };
                read.push((chunk.ordinal, passage.sha256()));
                if read.len() < *expected {
                    continue;
                }
                // The rows come in the order of the chunk IDs, where 10 is
                // before 2.
                read.sort_unstable();
                let mut digest = PassageDigest::default();
                for (_, passage) in read.drain(..) {
                    digest.add(passage);
                }
                waiting.remove(&chunk.source_id);
                digests.insert(chunk.source_id, digest);
            }
        }
        match waiting.is_empty() {
            true => Ok(digests),
            false => Err(changed()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_setting_is_off_until_a_number_is_given() {
        for off in [None, Some(""), Some("off")] {
            assert_eq!(passages_in_parts_from(off).unwrap(), None);
        }
        assert_eq!(passages_in_parts_from(Some(" 7 ")).unwrap(), Some(7));
        for wrong in ["0", "many", "-1"] {
            assert!(passages_in_parts_from(Some(wrong)).is_err(), "{wrong}");
        }
    }

    #[test]
    fn each_member_of_a_passage_changes_its_digest() {
        let metadata = serde_json::json!({"b": 1, "a": {"d": 1, "c": 2}});
        let usual = || WholePassage {
            chunk_id: "s#0",
            ordinal: 0,
            text_sha256: [1; 32],
            source_hash: "h",
            source_path: "p",
            metadata: &metadata,
            embedding: Some(&[0.5]),
        };
        let other = serde_json::json!({"b": 1, "a": {"d": 1, "c": 3}});
        let changed = [
            WholePassage {
                chunk_id: "s#1",
                ..usual()
            },
            WholePassage {
                ordinal: 1,
                ..usual()
            },
            WholePassage {
                text_sha256: [2; 32],
                ..usual()
            },
            WholePassage {
                source_hash: "hp",
                source_path: "",
                ..usual()
            },
            WholePassage {
                metadata: &other,
                ..usual()
            },
            WholePassage {
                embedding: Some(&[0.25]),
                ..usual()
            },
            WholePassage {
                embedding: None,
                ..usual()
            },
            WholePassage {
                embedding: Some(&[]),
                ..usual()
            },
        ];
        let digests: HashSet<_> = changed.iter().map(WholePassage::sha256).collect();
        assert_eq!(digests.len(), changed.len());
        assert!(!digests.contains(&usual().sha256()));
    }

    #[test]
    fn a_number_form_is_a_letter_and_five_digits() {
        for text in ["see US4436097.", "a12345", "x é12345"] {
            assert!(may_hold_number_form(text), "{text}");
        }
        for text in [
            "",
            "US1234",
            "US 4436097",
            "12345",
            "US4,436,097",
            "a-12345",
        ] {
            assert!(!may_hold_number_form(text), "{text}");
        }
    }
}

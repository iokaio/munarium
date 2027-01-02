// SPDX-License-Identifier: Apache-2.0
//! The documents of a collection, as the generation of its vocabulary sees them.
//!
//! A fingerprint tells whether they have changed since a vocabulary was made.
//! It detects changes and proves nothing about the content; each sampled
//! document is checked with its own SHA-256.
//!
//! It has two forms. The old one hashes one text that names every document.
//! PostgreSQL refuses such a text above 1 GB, which is about 10 million
//! documents. The new one starts with [`NEW_FORM`], combines one hash for each
//! document and needs neither sorting nor a large value. Servers before 1.7.3
//! know only the old form and would pay for another vocabulary when they see
//! the new one, so [`read`] stores it only where that cannot happen.
use serde::{Deserialize, Serialize};
use sqlx::{PgPool, Row};
use std::collections::BTreeMap;

const NEW_FORM: &str = "2:";

#[derive(Clone, Copy)]
struct Limits {
    /// Up to this number of documents the old form stays, as it is quick there.
    documents_in_old_form: i64,
    /// The longest text that PostgreSQL can make: an allocation of at most
    /// 1,073,741,823 bytes, of which a text uses four for its header.
    old_form_bytes: i64,
    /// Types with more documents are read in the order of their IDs until
    /// enough are found. Those with fewer are read all at once.
    few_documents: i64,
}

const LIMITS: Limits = Limits {
    documents_in_old_form: 1_000_000,
    old_form_bytes: 1_073_741_819,
    few_documents: 10_000,
};

/// The documents that retention does not deny, at one moment.
#[derive(Clone, Debug)]
pub struct Corpus {
    /// The fingerprint to store with a vocabulary that is made from them.
    pub fingerprint: String,
    /// Whether the stored fingerprint describes them, in either form.
    pub unchanged: bool,
    pub documents: i64,
    /// Number of documents of each media type.
    types: BTreeMap<String, i64>,
    /// From [`Limits`].
    few_documents: i64,
}

/// Reads the collection and compares it with the `stored` fingerprint.
/// `new_form` says that every Server understands the new form.
pub async fn read(
    pool: &PgPool,
    tenant: &str,
    collection: &str,
    stored: Option<&str>,
    new_form: bool,
) -> sqlx::Result<Corpus> {
    read_within(pool, tenant, collection, stored, new_form, LIMITS).await
}

async fn read_within(
    pool: &PgPool,
    tenant: &str,
    collection: &str,
    stored: Option<&str>,
    new_form: bool,
    limits: Limits,
) -> sqlx::Result<Corpus> {
    // Both forms have to describe the same moment: a stored value that is equal
    // in one form is replaced by the other.
    let mut tx = pool
        .begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .await?;
    let rows = sqlx::query(
        "SELECT s.media_type, count(*) AS documents,
                sum(octet_length(s.source_id) + octet_length(s.content_hash) + 2)::bigint AS bytes,
                bit_xor(hashtextextended(s.source_id || ':' || s.content_hash, 1)) AS mixed,
                sum(hashtextextended(s.source_id || ':' || s.content_hash, 2))::text AS total
           FROM collection_sources cs
           JOIN sources s ON s.tenant_id = cs.tenant_id AND s.source_id = cs.source_id
          WHERE cs.tenant_id = $1 AND cs.collection_id = $2
            AND NOT EXISTS (SELECT 1 FROM source_retention r
                             WHERE r.tenant_id = cs.tenant_id AND r.source_id = cs.source_id
                               AND r.denied)
          GROUP BY s.media_type",
    )
    .bind(tenant)
    .bind(collection)
    .fetch_all(&mut *tx)
    .await?;
    let mut types = BTreeMap::new();
    let (mut documents, mut bytes, mut mixed, mut total) = (0_i64, 0_i64, 0_i64, 0_i128);
    for row in rows {
        let count: i64 = row.try_get("documents")?;
        documents += count;
        bytes += row.try_get::<i64, _>("bytes")?;
        mixed ^= row.try_get::<i64, _>("mixed")?;
        total += row
            .try_get::<String, _>("total")?
            .parse::<i128>()
            .map_err(|e| sqlx::Error::Decode(Box::new(e)))?;
        types.insert(row.try_get("media_type")?, count);
    }
    let new = format!("{NEW_FORM}{documents}:{mixed}:{total}");
    // Each document counted a comma; the last one has none.
    let old_fits = bytes - 1 <= limits.old_form_bytes;
    let use_new = !old_fits || (new_form && documents > limits.documents_in_old_form);
    let compare_old = old_fits && stored.is_some_and(|s| !s.starts_with(NEW_FORM));
    let old: Option<String> = if !use_new || compare_old {
        sqlx::query_scalar(
            "SELECT COALESCE(md5(string_agg(s.source_id || ':' || s.content_hash, ','
                                            ORDER BY s.source_id)), '')
               FROM collection_sources cs
               JOIN sources s ON s.tenant_id = cs.tenant_id AND s.source_id = cs.source_id
              WHERE cs.tenant_id = $1 AND cs.collection_id = $2
                AND NOT EXISTS (SELECT 1 FROM source_retention r
                                 WHERE r.tenant_id = cs.tenant_id AND r.source_id = cs.source_id
                                   AND r.denied)",
        )
        .bind(tenant)
        .bind(collection)
        .fetch_one(&mut *tx)
        .await?
    } else {
        None
    };
    tx.commit().await?;
    let unchanged = stored.is_some_and(|s| s == new || old.as_deref() == Some(s));
    Ok(Corpus {
        fingerprint: match old {
            Some(old) if !use_new => old,
            _ => new,
        },
        unchanged,
        documents,
        types,
        few_documents: limits.few_documents,
    })
}

/// What a vocabulary was generated from, so that a later look can tell how much
/// has changed since.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Basis {
    /// That of the vocabulary. With another one, this describes an older one.
    pub fingerprint: String,
    pub documents: i64,
    /// Digest of the sampled documents and their hashes.
    pub sampled: String,
    /// Digest of the rules for the sample and the model.
    pub rules: String,
}

/// The basis of the vocabulary with this `fingerprint`, if it is known.
pub async fn basis(
    pool: &PgPool,
    tenant: &str,
    collection: &str,
    fingerprint: &str,
) -> sqlx::Result<Option<Basis>> {
    let stored: Option<Option<serde_json::Value>> = sqlx::query_scalar(
        "SELECT generated_from FROM collection_vocabularies
          WHERE tenant_id = $1 AND collection_id = $2",
    )
    .bind(tenant)
    .bind(collection)
    .fetch_optional(pool)
    .await?;
    Ok(stored
        .flatten()
        .and_then(|value| serde_json::from_value::<Basis>(value).ok())
        .filter(|basis| basis.fingerprint == fingerprint))
}

/// Stores the other form of a fingerprint that describes the same documents.
/// The vocabulary and its revision stay, so cached answers stay valid. As
/// after every write of this row, the next question rebuilds the phrase index.
pub async fn rewrite(
    pool: &PgPool,
    tenant: &str,
    collection: &str,
    revision: i64,
    stored: &str,
    fingerprint: &str,
) -> sqlx::Result<()> {
    sqlx::query(
        "UPDATE collection_vocabularies
            SET vocabulary = jsonb_set(vocabulary, '{corpus_fingerprint}', to_jsonb($5::text)),
                generated_from = CASE WHEN generated_from->>'fingerprint' = $4
                    THEN jsonb_set(generated_from, '{fingerprint}', to_jsonb($5::text)) END
          WHERE tenant_id = $1 AND collection_id = $2 AND revision = $3
            AND vocabulary->>'corpus_fingerprint' = $4",
    )
    .bind(tenant)
    .bind(collection)
    .bind(revision)
    .bind(stored)
    .bind(fingerprint)
    .execute(pool)
    .await?;
    Ok(())
}

impl Corpus {
    /// IDs and media types of the first `limit` documents in the order of their
    /// IDs, or of the first `limit` of each type. An empty `media_types` permits
    /// every type.
    pub async fn first(
        &self,
        pool: &PgPool,
        tenant: &str,
        collection: &str,
        media_types: &[String],
        limit: usize,
        each_type: bool,
    ) -> sqlx::Result<Vec<(String, String)>> {
        let permitted = self
            .types
            .iter()
            .filter(|(name, _)| media_types.is_empty() || media_types.contains(name));
        if !each_type {
            let names: Vec<&str> = permitted.map(|(name, _)| name.as_str()).collect();
            return in_order(pool, tenant, collection, &names, limit).await;
        }
        // The sample takes one document of each type in turn, in the order of
        // the types, so it never reaches a type after the first `limit`.
        let (few, many): (Vec<_>, Vec<_>) = permitted
            .take(limit)
            .partition(|(_, count)| **count <= self.few_documents);
        let mut found = Vec::new();
        if !few.is_empty() {
            let names: Vec<&str> = few.iter().map(|(name, _)| name.as_str()).collect();
            found = sqlx::query_as(
                "SELECT source_id, media_type FROM (
                     SELECT s.source_id, s.media_type,
                            row_number() OVER (PARTITION BY s.media_type ORDER BY s.source_id) AS place
                       FROM collection_sources cs
                       JOIN sources s ON s.tenant_id = cs.tenant_id AND s.source_id = cs.source_id
                      WHERE cs.tenant_id = $1 AND cs.collection_id = $2 AND s.media_type = ANY($3)
                        AND NOT EXISTS (SELECT 1 FROM source_retention r
                                         WHERE r.tenant_id = cs.tenant_id
                                           AND r.source_id = cs.source_id AND r.denied)
                 ) AS numbered
                  WHERE place <= $4 ORDER BY source_id",
            )
            .bind(tenant)
            .bind(collection)
            .bind(&names)
            .bind(limit as i64)
            .fetch_all(pool)
            .await?;
        }
        for (name, _) in many {
            found.extend(in_order(pool, tenant, collection, &[name.as_str()], limit).await?);
        }
        Ok(found)
    }
}

async fn in_order(
    pool: &PgPool,
    tenant: &str,
    collection: &str,
    media_types: &[&str],
    limit: usize,
) -> sqlx::Result<Vec<(String, String)>> {
    sqlx::query_as(
        "SELECT s.source_id, s.media_type
           FROM collection_sources cs
           JOIN sources s ON s.tenant_id = cs.tenant_id AND s.source_id = cs.source_id
          WHERE cs.tenant_id = $1 AND cs.collection_id = $2 AND s.media_type = ANY($3)
            AND NOT EXISTS (SELECT 1 FROM source_retention r
                             WHERE r.tenant_id = cs.tenant_id AND r.source_id = cs.source_id
                               AND r.denied)
          ORDER BY cs.source_id LIMIT $4",
    )
    .bind(tenant)
    .bind(collection)
    .bind(media_types)
    .bind(limit as i64)
    .fetch_all(pool)
    .await
}

/// The content hash of each of `ids` that belongs to the collection, is not
/// denied and has a permitted type.
pub async fn hashes(
    pool: &PgPool,
    tenant: &str,
    collection: &str,
    ids: &[String],
    media_types: &[String],
) -> sqlx::Result<BTreeMap<String, String>> {
    let rows: Vec<(String, String)> = sqlx::query_as(
        "SELECT s.source_id, s.content_hash
           FROM collection_sources cs
           JOIN sources s ON s.tenant_id = cs.tenant_id AND s.source_id = cs.source_id
          WHERE cs.tenant_id = $1 AND cs.collection_id = $2 AND cs.source_id = ANY($3)
            AND (cardinality($4::text[]) = 0 OR s.media_type = ANY($4))
            AND NOT EXISTS (SELECT 1 FROM source_retention r
                             WHERE r.tenant_id = cs.tenant_id AND r.source_id = cs.source_id
                               AND r.denied)",
    )
    .bind(tenant)
    .bind(collection)
    .bind(ids)
    .bind(media_types)
    .fetch_all(pool)
    .await?;
    Ok(rows.into_iter().collect())
}

#[cfg(test)]
mod tests;

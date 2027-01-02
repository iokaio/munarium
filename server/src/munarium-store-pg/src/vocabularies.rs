// SPDX-License-Identifier: Apache-2.0
//! The search vocabulary of each collection and the settings of a tenant for
//! generating it. The document and its revision always win; the phrase rows
//! are derived from them, for the lookup of a question.

use crate::storage_err;
use munarium_core::{KernelError, Result};
use serde::{de::DeserializeOwned, Serialize};
use serde_json::Value;
use sqlx::types::Json;
use sqlx::{PgConnection, PgPool};

pub async fn settings(pool: &PgPool, tenant: &str) -> Result<Option<(Value, i64)>> {
    sqlx::query_as("SELECT settings, revision FROM vocabulary_settings WHERE tenant_id=$1")
        .bind(tenant)
        .fetch_optional(pool)
        .await
        .map_err(storage_err)
}

/// Replace the settings of this revision, 0 for none. `None` if another
/// revision is stored.
pub async fn put_settings(
    pool: &PgPool,
    tenant: &str,
    settings: &Value,
    expected: i64,
) -> Result<Option<i64>> {
    if expected == 0 {
        sqlx::query_scalar("INSERT INTO vocabulary_settings(tenant_id,settings,revision) VALUES($1,$2,1) ON CONFLICT DO NOTHING RETURNING revision")
            .bind(tenant)
            .bind(settings)
            .fetch_optional(pool)
            .await
    } else {
        sqlx::query_scalar("UPDATE vocabulary_settings SET settings=$2,revision=revision+1 WHERE tenant_id=$1 AND revision=$3 RETURNING revision")
            .bind(tenant)
            .bind(settings)
            .bind(expected)
            .fetch_optional(pool)
            .await
    }
    .map_err(storage_err)
}

/// Collections whose vocabulary the automatic generation should look at, those
/// that waited longest first.
pub async fn due(pool: &PgPool, tenant: &str, limit: i64) -> Result<Vec<String>> {
    sqlx::query_scalar(
        "SELECT collection_id FROM vocabulary_candidates($1)
          ORDER BY attempted_at NULLS FIRST, collection_id LIMIT $2",
    )
    .bind(tenant)
    .bind(limit)
    .fetch_all(pool)
    .await
    .map_err(storage_err)
}

/// Revision of the document, revision of its phrase rows, and one bit for each
/// number of words that a phrase has.
pub type Index = (i64, Option<i64>, Option<i64>);

/// Phrases for [`VocabularyOf::add_phrases`]. All lists have the same length.
#[derive(Default)]
pub struct Phrases<'a> {
    pub groups: Vec<i32>,
    /// The position in the group.
    pub positions: Vec<i32>,
    pub phrases: Vec<&'a str>,
    pub words: Vec<String>,
}

/// The vocabulary of one collection.
#[derive(Clone, Copy)]
pub struct VocabularyOf<'a> {
    pub tenant: &'a str,
    pub collection: &'a str,
}

impl VocabularyOf<'_> {
    /// Document, revision and whether it is being generated.
    pub async fn find(&self, pool: &PgPool) -> Result<Option<(Value, i64, bool)>> {
        sqlx::query_as("SELECT vocabulary, revision, COALESCE(lease_until>now(),false) FROM collection_vocabularies WHERE tenant_id=$1 AND collection_id=$2")
            .bind(self.tenant)
            .bind(self.collection)
            .fetch_optional(pool)
            .await
            .map_err(storage_err)
    }

    pub async fn revision(&self, pool: &PgPool) -> Result<Option<i64>> {
        sqlx::query_scalar(
            "SELECT revision FROM collection_vocabularies WHERE tenant_id=$1 AND collection_id=$2",
        )
        .bind(self.tenant)
        .bind(self.collection)
        .fetch_optional(pool)
        .await
        .map_err(storage_err)
    }

    /// Keep the collection active until the transaction ends.
    pub async fn lock_active(&self, db: &mut PgConnection) -> Result<()> {
        let status: Option<String> = sqlx::query_scalar(
            "SELECT status FROM collections WHERE tenant_id=$1 AND id=$2 FOR SHARE",
        )
        .bind(self.tenant)
        .bind(self.collection)
        .fetch_optional(db)
        .await
        .map_err(storage_err)?;
        if status.as_deref() != Some("active") {
            return Err(KernelError::NotFound {
                kind: "collection",
                id: self.collection.to_owned(),
            });
        }
        Ok(())
    }

    /// Replace the document of this revision, 0 for none, and end a running
    /// generation. `None` if another revision is stored.
    pub async fn save(
        &self,
        db: &mut PgConnection,
        document: &(impl Serialize + Sync),
        expected: i64,
    ) -> Result<Option<i64>> {
        let document = Json(document);
        if expected == 0 {
            sqlx::query_scalar("INSERT INTO collection_vocabularies(tenant_id,collection_id,vocabulary) VALUES($1,$2,$3) ON CONFLICT DO NOTHING RETURNING revision")
                .bind(self.tenant)
                .bind(self.collection)
                .bind(document)
                .fetch_optional(db)
                .await
        } else {
            sqlx::query_scalar("UPDATE collection_vocabularies SET vocabulary=$3,revision=revision+1,lease_id=NULL,lease_until=NULL
            WHERE tenant_id=$1 AND collection_id=$2 AND revision=$4 RETURNING revision")
                .bind(self.tenant)
                .bind(self.collection)
                .bind(document)
                .bind(expected)
                .fetch_optional(db)
                .await
        }
        .map_err(storage_err)
    }

    /// Take the generation for five minutes. False if it is running or the
    /// revision changed.
    pub async fn claim(&self, pool: &PgPool, revision: i64, lease: &str) -> Result<bool> {
        let claimed = sqlx::query("UPDATE collection_vocabularies SET lease_id=$4,lease_until=now()+interval '5 minutes',attempted_at=now()
        WHERE tenant_id=$1 AND collection_id=$2 AND revision=$3 AND (lease_until IS NULL OR lease_until<now())")
            .bind(self.tenant)
            .bind(self.collection)
            .bind(revision)
            .bind(lease)
            .execute(pool)
            .await
            .map_err(storage_err)?;
        Ok(claimed.rows_affected() == 1)
    }

    /// Store the generated document and what it was generated from. `None` if
    /// the lease or the revision is no longer the one that was claimed.
    pub async fn complete(
        &self,
        db: &mut PgConnection,
        document: &Value,
        basis: &Value,
        revision: i64,
        lease: &str,
    ) -> Result<Option<i64>> {
        sqlx::query_scalar("UPDATE collection_vocabularies SET vocabulary=$4,generated_from=$6,revision=revision+1,lease_id=NULL,lease_until=NULL
            WHERE tenant_id=$1 AND collection_id=$2 AND revision=$3 AND lease_id=$5 RETURNING revision")
            .bind(self.tenant)
            .bind(self.collection)
            .bind(revision)
            .bind(document)
            .bind(lease)
            .bind(basis)
            .fetch_optional(db)
            .await
            .map_err(storage_err)
    }

    /// Give back a claimed generation that failed.
    pub async fn fail(&self, pool: &PgPool, revision: i64, lease: &str) -> Result<()> {
        sqlx::query("UPDATE collection_vocabularies SET lease_id=NULL,lease_until=NULL,vocabulary=jsonb_set(vocabulary,'{status}','\"generation-failed\"')
            WHERE tenant_id=$1 AND collection_id=$2 AND revision=$3 AND lease_id=$4")
            .bind(self.tenant)
            .bind(self.collection)
            .bind(revision)
            .bind(lease)
            .execute(pool)
            .await
            .map_err(storage_err)?;
        Ok(())
    }

    /// Record a failure for which no generation is running any more.
    pub async fn note_failure(&self, pool: &PgPool, revision: i64) -> Result<()> {
        sqlx::query("UPDATE collection_vocabularies SET vocabulary=jsonb_set(vocabulary,'{status}','\"generation-failed\"')
                    WHERE tenant_id=$1 AND collection_id=$2 AND revision=$3 AND (lease_until IS NULL OR lease_until<now()) AND vocabulary->>'origin'!='manual'")
            .bind(self.tenant)
            .bind(self.collection)
            .bind(revision)
            .execute(pool)
            .await
            .map_err(storage_err)?;
        Ok(())
    }

    /// Put the collection at the end of [`due`].
    pub async fn note_attempt(&self, pool: &PgPool, revision: i64) -> Result<()> {
        sqlx::query("UPDATE collection_vocabularies SET attempted_at=now() WHERE tenant_id=$1 AND collection_id=$2 AND revision=$3")
            .bind(self.tenant)
            .bind(self.collection)
            .bind(revision)
            .execute(pool)
            .await
            .map_err(storage_err)?;
        Ok(())
    }

    pub async fn add_phrases(
        &self,
        db: &mut PgConnection,
        revision: i64,
        rows: Phrases<'_>,
    ) -> Result<()> {
        sqlx::query(
            "INSERT INTO vocabulary_phrases
              (tenant_id,collection_id,revision,group_no,phrase_no,phrase,word_key)
              SELECT $1,$2,$3,* FROM unnest($4::int[],$5::int[],$6::text[],$7::text[])",
        )
        .bind(self.tenant)
        .bind(self.collection)
        .bind(revision)
        .bind(rows.groups)
        .bind(rows.positions)
        .bind(rows.phrases)
        .bind(rows.words)
        .execute(db)
        .await
        .map_err(storage_err)?;
        Ok(())
    }

    /// All phrases of this revision are stored.
    pub async fn publish_index(
        &self,
        db: &mut PgConnection,
        revision: i64,
        lengths: i64,
    ) -> Result<()> {
        sqlx::query(
            "UPDATE collection_vocabularies SET indexed_revision=$3,indexed_lengths=$4
                WHERE tenant_id=$1 AND collection_id=$2 AND revision=$3",
        )
        .bind(self.tenant)
        .bind(self.collection)
        .bind(revision)
        .bind(lengths)
        .execute(db)
        .await
        .map_err(storage_err)?;
        Ok(())
    }

    /// The index of an active collection, with revision 0 if it has no
    /// vocabulary. `None` if there is no such collection.
    pub async fn index(&self, db: &mut PgConnection) -> Result<Option<Index>> {
        sqlx::query_as(
            "SELECT COALESCE(v.revision,0),v.indexed_revision,v.indexed_lengths
             FROM collections c LEFT JOIN collection_vocabularies v
               ON v.tenant_id=c.tenant_id AND v.collection_id=c.id
             WHERE c.tenant_id=$1 AND c.id=$2 AND c.status='active'",
        )
        .bind(self.tenant)
        .bind(self.collection)
        .fetch_optional(db)
        .await
        .map_err(storage_err)
    }

    /// Keep the index until the transaction ends.
    pub async fn lock_index(&self, db: &mut PgConnection) -> Result<Option<Index>> {
        sqlx::query_as(
            "SELECT revision,indexed_revision,indexed_lengths FROM collection_vocabularies
         WHERE tenant_id=$1 AND collection_id=$2 FOR UPDATE",
        )
        .bind(self.tenant)
        .bind(self.collection)
        .fetch_optional(db)
        .await
        .map_err(storage_err)
    }

    pub async fn document<T>(&self, db: &mut PgConnection) -> Result<T>
    where
        T: DeserializeOwned + Send + Unpin + 'static,
    {
        let document: Json<T> = sqlx::query_scalar(
            "SELECT vocabulary FROM collection_vocabularies
             WHERE tenant_id=$1 AND collection_id=$2",
        )
        .bind(self.tenant)
        .bind(self.collection)
        .fetch_one(db)
        .await
        .map_err(storage_err)?;
        Ok(document.0)
    }

    pub async fn remove_phrases(&self, db: &mut PgConnection) -> Result<()> {
        sqlx::query("DELETE FROM vocabulary_phrases WHERE tenant_id=$1 AND collection_id=$2")
            .bind(self.tenant)
            .bind(self.collection)
            .execute(db)
            .await
            .map_err(storage_err)?;
        Ok(())
    }

    /// The groups with a phrase of exactly these words.
    ///
    /// A single ANY filter can scan the entire revision when estimates are
    /// stale. Keep one equality lookup per key in the lateral subquery.
    pub async fn groups_with(
        &self,
        db: &mut PgConnection,
        revision: i64,
        words: &[String],
    ) -> Result<Vec<i32>> {
        sqlx::query_scalar(
            "SELECT DISTINCT group_no FROM unnest($4::text[]) AS k(word)
                 CROSS JOIN LATERAL (
                     SELECT group_no FROM vocabulary_phrases
                     WHERE tenant_id=$1 AND collection_id=$2 AND revision=$3
                       AND word_key COLLATE \"C\" = k.word OFFSET 0
                 ) AS matches",
        )
        .bind(self.tenant)
        .bind(self.collection)
        .bind(revision)
        .bind(words)
        .fetch_all(db)
        .await
        .map_err(storage_err)
    }

    /// The phrases of each of these groups, in the order of the group numbers.
    pub async fn groups(
        &self,
        db: &mut PgConnection,
        revision: i64,
        groups: &[i32],
    ) -> Result<Vec<Vec<String>>> {
        sqlx::query_scalar(
            "SELECT (SELECT array_agg(phrase ORDER BY phrase_no)
                              FROM vocabulary_phrases
                              WHERE tenant_id=$1 AND collection_id=$2 AND revision=$3 AND group_no=g.id)
                     FROM unnest($4::int[]) AS g(id) ORDER BY g.id",
        )
        .bind(self.tenant)
        .bind(self.collection)
        .bind(revision)
        .bind(groups)
        .fetch_all(db)
        .await
        .map_err(storage_err)
    }
}

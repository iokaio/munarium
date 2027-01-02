// SPDX-License-Identifier: Apache-2.0
//! The governance policy of a collection. Every change adds a revision, and
//! the newest one is in force. The policy is opaque here; the Server checks
//! its content.

use crate::storage_err;
use munarium_core::Result;
use serde_json::Value;
use sqlx::{PgPool, Postgres, Transaction};

/// The policy in force and its revision.
pub type Revision = (Value, i64);

const LATEST: &str = "SELECT policy, revision FROM collection_governance
     WHERE tenant_id = $1 AND collection_id = $2 ORDER BY revision DESC LIMIT 1";

pub async fn latest(pool: &PgPool, tenant: &str, collection: &str) -> Result<Option<Revision>> {
    sqlx::query_as(LATEST)
        .bind(tenant)
        .bind(collection)
        .fetch_optional(pool)
        .await
        .map_err(storage_err)
}

/// Whether an activated index of the collection holds this version of a source.
pub async fn is_indexed(
    pool: &PgPool,
    tenant: &str,
    index_version: &str,
    collection: &str,
    source_id: &str,
    content_hash: &str,
) -> Result<bool> {
    sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM collection_chunks c
             JOIN index_versions i ON i.tenant_id = $1 AND i.id = $2
            WHERE c.tenant_id = $1
              AND c.index_version_id = ANY(ARRAY[$2, (SELECT passage_base($1, $2))])
              AND c.collection_id = $3 AND c.source_id = $4 AND c.source_hash = $5
              AND i.activated_at IS NOT NULL
              AND (c.index_version_id = $2 OR NOT EXISTS(
                      SELECT 1 FROM index_version_replaced r
                       WHERE r.tenant_id = $1 AND r.index_version_id = $2 AND r.source_id = $4)))
             OR EXISTS(SELECT 1 FROM index_passage_places p
                  JOIN index_versions i ON i.tenant_id = $1 AND i.id = $2
                  JOIN index_filter_sources f ON f.tenant_id = $1 AND f.index_version_id = $2
                 WHERE p.tenant_id = $1 AND p.index_version_id = $2 AND i.collection_id = $3
                   AND i.activated_at IS NOT NULL AND f.source_id = $4 AND f.source_hash = $5
                   AND f.passages > 0)",
    )
    // Plan with the collection ID, so that only its partition is locked.
    .persistent(crate::session::named())
    .bind(tenant)
    .bind(index_version)
    .bind(collection)
    .bind(source_id)
    .bind(content_hash)
    .fetch_one(pool)
    .await
    .map_err(storage_err)
}

/// A change of one policy. It keeps other changes of the same collection
/// waiting until `add` or until it is dropped.
pub struct Change {
    tx: Transaction<'static, Postgres>,
    tenant: String,
    collection: String,
    pub previous: Option<Revision>,
}

impl Change {
    pub async fn begin(pool: &PgPool, tenant: &str, collection: &str) -> Result<Self> {
        let mut tx = pool.begin().await.map_err(storage_err)?;
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
            .bind(format!("governance/{tenant}/{collection}"))
            .execute(&mut *tx)
            .await
            .map_err(storage_err)?;
        let previous = sqlx::query_as(LATEST)
            .bind(tenant)
            .bind(collection)
            .fetch_optional(&mut *tx)
            .await
            .map_err(storage_err)?;
        Ok(Self {
            tx,
            tenant: tenant.into(),
            collection: collection.into(),
            previous,
        })
    }

    /// Add the new revision and commit.
    pub async fn add(mut self, revision: i64, policy: &Value, actor: &str) -> Result<()> {
        sqlx::query(
            "INSERT INTO collection_governance
               (tenant_id, collection_id, revision, policy, actor_uid)
             VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(&self.tenant)
        .bind(&self.collection)
        .bind(revision)
        .bind(policy)
        .bind(actor)
        .execute(&mut *self.tx)
        .await
        .map_err(storage_err)?;
        self.tx.commit().await.map_err(storage_err)
    }
}

// SPDX-License-Identifier: Apache-2.0
//! `PgSourceStore` — the Postgres `SourceStore` backend.
//!
//! Lives here rather than in `munarium-retrieval-pg` because it is a STORAGE
//! backend, not a retrieval one: nothing about it is a search concern, and
//! AppState reached into the retrieval crate purely to construct it. That was a
//! layering inversion the stage 1 extraction corrected.
//!
//! Document bytes in a `source_blobs` table. This is the fallback that keeps
//! `docker compose up` and `cargo test --workspace` working with no cloud
//! account; production runs an `munarium-store-objects` backend. Bytes live in
//! their own table rather than a column on `sources`, so the object-store
//! seam does not depend on the metadata row's write ordering.

mod original;
mod write;

use async_trait::async_trait;
use munarium_core::sources::{
    buffered, SourceDigest, SourceKey, SourceReadResult, SourceReceiver, SourceStore, SourceWrite,
    SourceWriteResult,
};
use munarium_core::{KernelError, Result};
use sqlx::PgPool;
use std::sync::Arc;
use tokio::sync::Semaphore;

use crate::storage_err;

pub struct PgSourceStore {
    pool: PgPool,
    downloads: original::Admission,
    uploads: Arc<Semaphore>,
}

impl PgSourceStore {
    pub fn new(pool: PgPool) -> Self {
        Self {
            downloads: original::Admission::new(&pool),
            uploads: write::allowance(0),
            pool,
        }
    }

    /// The bytes of large originals that this store may write at once. The
    /// smallest value is the size of the largest original.
    pub fn with_upload_bytes(mut self, bytes: u64) -> Self {
        self.uploads = write::allowance(bytes);
        self
    }
}

fn blob_query<'a>(
    statement: &'static str,
    key: &'a SourceKey,
) -> sqlx::QueryBuilder<'a, sqlx::Postgres> {
    let mut query = crate::tenant_query(statement, &key.tenant);
    query.push(" AND blob_name = ").push_bind(key.blob_name());
    query
}

#[async_trait]
impl SourceStore for PgSourceStore {
    async fn put(&self, key: &SourceKey, _media_type: &str, bytes: &[u8]) -> Result<String> {
        let mut tx = self.pool.begin().await.map_err(storage_err)?;
        crate::original_writers::pin(&mut tx).await?;
        let blob_name = key.blob_name();
        sqlx::query(
            "INSERT INTO source_blobs (tenant_id, blob_name, bytes)
             VALUES ($1, $2, $3)
             ON CONFLICT (tenant_id, blob_name) DO UPDATE SET bytes = EXCLUDED.bytes",
        )
        .bind(&key.tenant)
        .bind(&blob_name)
        .bind(bytes)
        .execute(&mut *tx)
        .await
        .map_err(storage_err)?;
        tx.commit().await.map_err(storage_err)?;
        Ok(format!("pg://source_blobs/{blob_name}"))
    }

    async fn begin_write<'a>(
        &'a self,
        key: &'a SourceKey,
        media_type: &'a str,
        expected: usize,
        limit: usize,
    ) -> SourceWriteResult<Box<dyn SourceWrite<'a> + 'a>> {
        if expected > limit || self.write_piece(expected) == expected {
            return buffered(self, key, media_type, expected, limit);
        }
        Ok(Box::new(write::begin(self, key, expected).await?))
    }

    fn write_piece(&self, len: usize) -> usize {
        len.min(write::PIECE)
    }

    async fn get(&self, key: &SourceKey) -> Result<Vec<u8>> {
        let row: Option<(Vec<u8>,)> = blob_query("SELECT bytes FROM source_blobs", key)
            .build_query_as()
            .fetch_optional(&self.pool)
            .await
            .map_err(storage_err)?;
        row.map(|(b,)| b).ok_or_else(|| KernelError::NotFound {
            kind: "source blob",
            id: key.blob_name(),
        })
    }

    async fn get_bounded(&self, key: &SourceKey, max_bytes: usize) -> Result<Vec<u8>> {
        let cap = i64::try_from(max_bytes)
            .map_err(|_| KernelError::Storage("source read limit exceeds BIGINT".into()))?;
        let bytes: Option<Option<Vec<u8>>> = blob_query(
            "SELECT CASE WHEN octet_length(bytes) <= $3 THEN bytes END
               FROM source_blobs",
            key,
        )
        .build_query_scalar()
        .bind(cap)
        .fetch_optional(&self.pool)
        .await
        .map_err(storage_err)?;
        bytes
            .ok_or_else(|| KernelError::NotFound {
                kind: "source blob",
                id: key.blob_name(),
            })?
            .ok_or_else(|| KernelError::Storage("source exceeds direct-build input limit".into()))
    }

    async fn digest(&self, key: &SourceKey) -> Result<SourceDigest> {
        // A substring per window repeatedly decompresses a TOASTed value.
        // Compute both facts in one snapshot and transfer only the result.
        let row: Option<(i32, String)> = sqlx::query_as(
            "SELECT octet_length(bytes), encode(sha256(bytes), 'hex')
             FROM source_blobs WHERE tenant_id=$1 AND blob_name=$2",
        )
        .bind(&key.tenant)
        .bind(key.blob_name())
        .fetch_optional(&self.pool)
        .await
        .map_err(storage_err)?;
        row.map(|(len, sha256)| SourceDigest::Complete {
            bytes_len: len as u64,
            sha256,
        })
        .ok_or_else(|| KernelError::NotFound {
            kind: "source blob",
            id: key.blob_name(),
        })
    }

    async fn read_to(
        &self,
        key: &SourceKey,
        len: u64,
        sink: &mut dyn SourceReceiver,
    ) -> SourceReadResult {
        self.downloads.stage(&self.pool, key, len, sink).await
    }

    async fn read_window(&self, key: &SourceKey, offset: u64) -> Result<(u64, Vec<u8>)> {
        // bytea offsets in substring are one-based. Fetch length and slice
        // from the same row snapshot, including for an empty document.
        let start = i32::try_from(offset).unwrap_or(i32::MAX).saturating_add(1);
        let row: Option<(i32, Vec<u8>)> = blob_query(
            "SELECT octet_length(bytes), substring(bytes FROM $3 FOR $4)
             FROM source_blobs",
            key,
        )
        .build_query_as()
        .bind(start)
        .bind(munarium_core::sources::SOURCE_WINDOW as i32)
        .fetch_optional(&self.pool)
        .await
        .map_err(storage_err)?;
        row.map(|(size, data)| (size as u64, data))
            .ok_or_else(|| KernelError::NotFound {
                kind: "source blob",
                id: key.blob_name(),
            })
    }

    async fn exists(&self, key: &SourceKey) -> Result<bool> {
        let row: Option<(i32,)> = blob_query("SELECT 1 FROM source_blobs", key)
            .build_query_as()
            .fetch_optional(&self.pool)
            .await
            .map_err(storage_err)?;
        Ok(row.is_some())
    }

    async fn delete(&self, key: &SourceKey) -> Result<()> {
        let mut tx = self.pool.begin().await.map_err(storage_err)?;
        crate::original_writers::pin(&mut tx).await?;
        blob_query("DELETE FROM source_blobs", key)
            .build()
            .execute(&mut *tx)
            .await
            .map_err(storage_err)?;
        tx.commit().await.map_err(storage_err)?;
        Ok(())
    }

    fn backend_id(&self) -> &'static str {
        "pg"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blob_queries_bind_tenant_before_name_and_parameters() {
        let key = SourceKey::new("sample's tenant", "notes.txt", "").unwrap();
        let mut query = blob_query("SELECT bytes FROM source_blobs", &key);
        query.push(" LIMIT ").push_bind(1_i64);
        assert_eq!(
            query.sql(),
            "SELECT bytes FROM source_blobs WHERE tenant_id = $1 AND blob_name = $2 LIMIT $3"
        );
    }
}

// SPDX-License-Identifier: Apache-2.0
//! Deployment settings and bounded reads of cached extraction data.

pub mod adoption;

use crate::storage_err;
use munarium_core::Result;
use sqlx::{PgPool, Postgres, Transaction};

#[derive(Debug, Clone, Copy)]
pub struct DocumentDefaults {
    pub larger_cache: bool,
    pub larger_workers: bool,
}

pub async fn load(pool: &PgPool) -> Result<DocumentDefaults> {
    let (larger_cache, larger_workers) = sqlx::query_as(
        "SELECT larger_cache, larger_workers FROM document_defaults WHERE singleton",
    )
    .fetch_one(pool)
    .await
    .map_err(storage_err)?;
    Ok(DocumentDefaults {
        larger_cache,
        larger_workers,
    })
}

/// Serialize worker adoption with claims and synchronous extraction. KEY
/// SHARE permits an unrelated cache update, but conflicts with the explicit
/// FOR UPDATE taken for worker adoption.
pub async fn guard_build(tx: &mut Transaction<'_, Postgres>, running: bool) -> Result<()> {
    let current: bool = sqlx::query_scalar(
        "SELECT larger_workers FROM document_defaults WHERE singleton FOR KEY SHARE",
    )
    .fetch_one(&mut **tx)
    .await
    .map_err(storage_err)?;
    if current != running {
        return Err(munarium_core::KernelError::InvalidInput(
            "Document worker defaults changed. Please restart this process before building indexes.".into(),
        ));
    }
    Ok(())
}

pub async fn cache_enabled(tx: &mut Transaction<'_, Postgres>) -> Result<bool> {
    sqlx::query_scalar("SELECT larger_cache FROM document_defaults WHERE singleton")
        .fetch_one(&mut **tx)
        .await
        .map_err(storage_err)
}

/// Hold the same row through the following payload read. A missing key
/// must remain a miss for this probe, even if a concurrent insert commits.
pub async fn lock_cache_sizes(
    tx: &mut Transaction<'_, Postgres>,
    tenant: &str,
    collection: &str,
    content: &[u8; 32],
    descriptor: &[u8; 32],
) -> Result<Option<(i32, i32)>> {
    let mut query = crate::tenant_query(
        "SELECT octet_length(text_bytes), octet_length(coordinates) FROM extraction_cache",
        tenant,
    );
    query
        .push(" AND collection_id = ")
        .push_bind(collection)
        .push(" AND content_sha256 = ")
        .push_bind(content.as_slice())
        .push(" AND descriptor_sha256 = ")
        .push_bind(descriptor.as_slice())
        .push(" FOR UPDATE");
    query
        .build_query_as()
        .fetch_optional(&mut **tx)
        .await
        .map_err(storage_err)
}

// SPDX-License-Identifier: Apache-2.0
//! The applied shapes of a tenant, as the YAML text that was applied. A
//! version never changes.

use crate::storage_err;
use munarium_core::Result;
use sqlx::PgPool;

/// Keeps the stored text if the version exists already.
pub async fn put(
    pool: &PgPool,
    tenant: &str,
    shape_ref: &str,
    yaml: &str,
    yaml_hash: &str,
) -> Result<()> {
    sqlx::query(
        "INSERT INTO shapes (tenant_id, shape_ref, yaml, yaml_hash)
         VALUES ($1, $2, $3, $4) ON CONFLICT (tenant_id, shape_ref) DO NOTHING",
    )
    .bind(tenant)
    .bind(shape_ref)
    .bind(yaml)
    .bind(yaml_hash)
    .execute(pool)
    .await
    .map_err(storage_err)?;
    Ok(())
}

/// The text of every shape.
pub async fn texts(pool: &PgPool, tenant: &str) -> Result<Vec<String>> {
    sqlx::query_scalar("SELECT yaml FROM shapes WHERE tenant_id = $1")
        .bind(tenant)
        .fetch_all(pool)
        .await
        .map_err(storage_err)
}

/// Reference and time of creation of every shape.
pub async fn dates(pool: &PgPool, tenant: &str) -> Result<Vec<(String, String)>> {
    sqlx::query_as("SELECT shape_ref, created_at::text FROM shapes WHERE tenant_id = $1")
        .bind(tenant)
        .fetch_all(pool)
        .await
        .map_err(storage_err)
}

/// Text and time of creation.
pub async fn find(
    pool: &PgPool,
    tenant: &str,
    shape_ref: &str,
) -> Result<Option<(String, String)>> {
    sqlx::query_as(
        "SELECT yaml, created_at::text FROM shapes WHERE tenant_id = $1 AND shape_ref = $2",
    )
    .bind(tenant)
    .bind(shape_ref)
    .fetch_optional(pool)
    .await
    .map_err(storage_err)
}

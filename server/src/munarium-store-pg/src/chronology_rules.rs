// SPDX-License-Identifier: Apache-2.0
//! The applied chronology rules of a tenant, as the YAML text that was
//! applied. Applying a name again replaces its text.

use crate::storage_err;
use munarium_core::Result;
use sqlx::PgPool;

pub async fn put(pool: &PgPool, tenant: &str, name: &str, yaml: &str) -> Result<()> {
    sqlx::query(
        "INSERT INTO chronology_rules (tenant_id, name, yaml) VALUES ($1, $2, $3)
         ON CONFLICT (tenant_id, name) DO UPDATE SET yaml = EXCLUDED.yaml",
    )
    .bind(tenant)
    .bind(name)
    .bind(yaml)
    .execute(pool)
    .await
    .map_err(storage_err)?;
    Ok(())
}

pub async fn text(pool: &PgPool, tenant: &str, name: &str) -> Result<Option<String>> {
    sqlx::query_scalar("SELECT yaml FROM chronology_rules WHERE tenant_id = $1 AND name = $2")
        .bind(tenant)
        .bind(name)
        .fetch_optional(pool)
        .await
        .map_err(storage_err)
}

/// Name and time of creation of each, by name.
pub async fn list(pool: &PgPool, tenant: &str) -> Result<Vec<(String, String)>> {
    sqlx::query_as(
        "SELECT name, created_at::text FROM chronology_rules
          WHERE tenant_id = $1 ORDER BY name",
    )
    .bind(tenant)
    .fetch_all(pool)
    .await
    .map_err(storage_err)
}

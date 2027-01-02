// SPDX-License-Identifier: Apache-2.0
//! The provider settings of a tenant, as the YAML text that was applied.
//!
//! The memory store has no counterpart: with one replica, the registry of
//! the Server holds them until the process ends.

use crate::storage_err;
use chrono::{DateTime, Utc};
use munarium_core::Result;
use sqlx::PgPool;

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct ProviderConfig {
    pub name: String,
    pub yaml: String,
    /// The time of the last change of the text. Applying the same text again
    /// does not count.
    pub text_changed_at: DateTime<Utc>,
}

pub struct PgProviderConfigs<'a> {
    pool: &'a PgPool,
    tenant: &'a str,
}

impl<'a> PgProviderConfigs<'a> {
    pub fn new(pool: &'a PgPool, tenant: &'a str) -> Self {
        Self { pool, tenant }
    }

    pub async fn put(&self, name: &str, yaml: &str) -> Result<()> {
        sqlx::query(
            "INSERT INTO provider_configs (tenant_id, name, yaml) VALUES ($1, $2, $3)
             ON CONFLICT (tenant_id, name) DO UPDATE SET yaml = EXCLUDED.yaml,
                 text_changed_at = CASE WHEN provider_configs.yaml = EXCLUDED.yaml
                                        THEN provider_configs.text_changed_at
                                        ELSE now() END",
        )
        .bind(self.tenant)
        .bind(name)
        .bind(yaml)
        .execute(self.pool)
        .await
        .map_err(storage_err)?;
        Ok(())
    }

    pub async fn get(&self, name: &str) -> Result<Option<ProviderConfig>> {
        sqlx::query_as(
            "SELECT name, yaml, text_changed_at FROM provider_configs
              WHERE tenant_id = $1 AND name = $2",
        )
        .bind(self.tenant)
        .bind(name)
        .fetch_optional(self.pool)
        .await
        .map_err(storage_err)
    }

    /// All settings of the tenant, by name.
    pub async fn list(&self) -> Result<Vec<ProviderConfig>> {
        sqlx::query_as(
            "SELECT name, yaml, text_changed_at FROM provider_configs
              WHERE tenant_id = $1 ORDER BY name",
        )
        .bind(self.tenant)
        .fetch_all(self.pool)
        .await
        .map_err(storage_err)
    }
}

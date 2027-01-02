// SPDX-License-Identifier: Apache-2.0
//! The applied runbooks of a tenant, as the YAML text that was applied.

use crate::storage_err;
use munarium_core::Result;
use sqlx::PgPool;

/// Reference and text of every version that was not removed.
pub async fn available(pool: &PgPool, tenant: &str) -> Result<Vec<(String, String)>> {
    sqlx::query_as(
        "SELECT runbook_ref, yaml FROM runbooks WHERE tenant_id = $1 AND status != 'removed'",
    )
    .bind(tenant)
    .fetch_all(pool)
    .await
    .map_err(storage_err)
}

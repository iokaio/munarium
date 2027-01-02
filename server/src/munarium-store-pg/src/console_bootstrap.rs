// SPDX-License-Identifier: Apache-2.0
//! The first credential of an installation without configured operators. Only
//! its hash is stored.

use crate::storage_err;
use munarium_core::Result;
use sqlx::PgPool;

/// End the credential. Its row stays, so none is issued again.
pub async fn end(pool: &PgPool, tenant: &str) -> Result<()> {
    sqlx::query(
        "UPDATE console_bootstrap SET expires_at = issued_at
              WHERE tenant_id = $1 AND expires_at > clock_timestamp()",
    )
    .bind(tenant)
    .execute(pool)
    .await
    .map_err(storage_err)?;
    Ok(())
}

/// Store a credential for 24 hours. True for the one replica whose insert
/// succeeded; an earlier row stays, also an expired one.
pub async fn issue(pool: &PgPool, tenant: &str, token_hash: &str) -> Result<bool> {
    let result = sqlx::query(
        "INSERT INTO console_bootstrap (tenant_id, token_hash, issued_at, expires_at)
         VALUES ($1, $2, now(), now() + interval '24 hours')
         ON CONFLICT (tenant_id) DO NOTHING",
    )
    .bind(tenant)
    .bind(token_hash)
    .execute(pool)
    .await
    .map_err(storage_err)?;
    Ok(result.rows_affected() == 1)
}

/// The hash of the credential while it is valid.
pub async fn active(pool: &PgPool, tenant: &str) -> Result<Option<String>> {
    sqlx::query_scalar(
        "SELECT token_hash FROM console_bootstrap WHERE tenant_id = $1 AND expires_at > now()",
    )
    .bind(tenant)
    .fetch_optional(pool)
    .await
    .map_err(storage_err)
}

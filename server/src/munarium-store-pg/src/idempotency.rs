// SPDX-License-Identifier: Apache-2.0
//! The answers of commands that were sent with an idempotency key.

use crate::storage_err;
use munarium_core::Result;
use sqlx::PgPool;

/// Hash of the request and the answer stored under a key.
pub async fn find(pool: &PgPool, tenant: &str, key: &str) -> Result<Option<(String, String)>> {
    sqlx::query_as(
        "SELECT request_hash, response_body FROM idempotency_keys
                  WHERE tenant_id = $1 AND key = $2",
    )
    .bind(tenant)
    .bind(key)
    .fetch_optional(pool)
    .await
    .map_err(storage_err)
}

/// Store the answer of a completed command. The first answer of a key stays.
pub async fn store(
    pool: &PgPool,
    tenant: &str,
    key: &str,
    request_hash: &str,
    response: &str,
) -> Result<()> {
    sqlx::query(
        "INSERT INTO idempotency_keys (tenant_id, key, request_hash, response_body, status_code)
                 VALUES ($1, $2, $3, $4, 200)
                 ON CONFLICT (tenant_id, key) DO NOTHING",
    )
    .bind(tenant)
    .bind(key)
    .bind(request_hash)
    .bind(response)
    .execute(pool)
    .await
    .map_err(storage_err)?;
    Ok(())
}

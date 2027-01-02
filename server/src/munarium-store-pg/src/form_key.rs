// SPDX-License-Identifier: Apache-2.0
//! The key of the console's action forms. Migration 0136 makes it once for
//! each database, so a form from one replica is accepted by every other one.
use munarium_core::Result;
use sqlx::PgPool;

pub async fn load(pool: &PgPool) -> Result<String> {
    sqlx::query_scalar("SELECT form_key FROM server_form_key")
        .fetch_one(pool)
        .await
        .map_err(crate::storage_err)
}

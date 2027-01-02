// SPDX-License-Identifier: Apache-2.0
//! Sign-ins that began at the identity provider and did not come back yet. The
//! state and the browser are stored as digests.

use crate::storage_err;
use munarium_core::Result;
use sqlx::{PgConnection, PgPool, Postgres, Transaction};

pub struct NewAttempt<'a> {
    pub state_hash: &'a str,
    pub browser_hash: &'a str,
    pub registration: &'a str,
    pub nonce: &'a str,
    pub verifier: &'a str,
    pub page: &'a str,
}

/// Each statement of this transaction sees what was committed before it.
pub async fn begin(pool: &PgPool) -> Result<Transaction<'static, Postgres>> {
    pool.begin_with("BEGIN ISOLATION LEVEL READ COMMITTED")
        .await
        .map_err(storage_err)
}

/// Store an attempt while at most `most` of them are kept.
pub async fn add(pool: &PgPool, new: NewAttempt<'_>, most: i64) -> Result<()> {
    // Serialize admission across replicas. Each statement sees commits made
    // before it acquired the lock. Keep used rows briefly to diagnose reuse.
    let mut tx = begin(pool).await?;
    sqlx::query(
        "SELECT pg_advisory_xact_lock(hashtextextended('munarium.console_oidc_attempts', 0))",
    )
    .execute(&mut *tx)
    .await
    .map_err(storage_err)?;
    // Bound cleanup after an idle period. At capacity always make room for
    // the new browser, even if every older attempt is still live.
    sqlx::query(
        "WITH oldest AS (
            SELECT state_hash, expires_at FROM console_oidc_attempts
            ORDER BY expires_at, state_hash LIMIT 64
         ), pruned AS (
            DELETE FROM console_oidc_attempts WHERE state_hash IN (
                SELECT state_hash FROM oldest WHERE expires_at <= statement_timestamp()
                UNION ALL
                (SELECT state_hash FROM oldest
                 WHERE (SELECT count(*) FROM console_oidc_attempts) >= $7
                 ORDER BY expires_at, state_hash LIMIT 1)
            )
         )
         INSERT INTO console_oidc_attempts (state_hash, browser_hash, registration, nonce, verifier, page)
         VALUES ($1, $2, $3, $4, $5, $6)",
    )
    .bind(new.state_hash)
    .bind(new.browser_hash)
    .bind(new.registration)
    .bind(new.nonce)
    .bind(new.verifier)
    .bind(new.page)
    .bind(most)
    .execute(&mut *tx)
    .await
    .map_err(storage_err)?;
    tx.commit().await.map_err(storage_err)
}

#[derive(sqlx::FromRow)]
pub struct Attempt {
    pub browser_hash: String,
    pub registration: String,
    pub expired: bool,
    /// `None` after the attempt was used, like `verifier`.
    pub nonce: Option<String>,
    pub verifier: Option<String>,
    pub page: String,
}

/// Lock an attempt, so that only one reply can use it.
pub async fn lock(db: &mut PgConnection, state_hash: &str) -> Result<Option<Attempt>> {
    sqlx::query_as(
        "SELECT browser_hash, registration, expires_at <= clock_timestamp() AS expired, nonce, verifier, page
           FROM console_oidc_attempts WHERE state_hash = $1 FOR UPDATE",
    )
    .bind(state_hash)
    .fetch_optional(db)
    .await
    .map_err(storage_err)
}

/// Remove the secrets of an attempt. False if it expired.
pub async fn use_up(db: &mut PgConnection, state_hash: &str) -> Result<bool> {
    let used = sqlx::query(
        "UPDATE console_oidc_attempts SET nonce = NULL, verifier = NULL
          WHERE state_hash = $1 AND expires_at > clock_timestamp()",
    )
    .bind(state_hash)
    .execute(db)
    .await
    .map_err(storage_err)?;
    Ok(used.rows_affected() == 1)
}

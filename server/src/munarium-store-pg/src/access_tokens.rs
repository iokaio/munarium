// SPDX-License-Identifier: Apache-2.0
//! The record of an issued capability token. It never holds the token itself.

use crate::storage_err;
use chrono::{DateTime, Utc};
use munarium_core::Result;
use sqlx::{PgExecutor, PgPool};

pub struct Issued<'a> {
    pub jti: &'a str,
    pub uid: &'a str,
    pub access_level: i32,
    pub compartments: &'a [String],
    pub scopes: &'a [String],
    pub runbook_refs: Option<&'a [String]>,
    pub mcp_sets: Option<&'a [String]>,
    pub issued_by: &'a str,
    pub expires_at: DateTime<Utc>,
    pub signing_id: Option<&'a str>,
}

/// Record a token before its caller receives it. The connection may be in a
/// transaction of the caller.
pub async fn record(db: impl PgExecutor<'_>, tenant: &str, token: &Issued<'_>) -> Result<()> {
    sqlx::query(
        "INSERT INTO access_tokens
           (tenant_id, jti, uid, access_level, compartments, scopes,
            runbook_refs, mcp_sets, issued_by, expires_at, signing_id)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11)",
    )
    .bind(tenant)
    .bind(token.jti)
    .bind(token.uid)
    .bind(token.access_level)
    .bind(token.compartments)
    .bind(token.scopes)
    .bind(token.runbook_refs)
    .bind(token.mcp_sets)
    .bind(token.issued_by)
    .bind(token.expires_at)
    .bind(token.signing_id)
    .execute(db)
    .await
    .map_err(storage_err)?;
    Ok(())
}

/// A valid token that may use MCP.
#[derive(sqlx::FromRow)]
pub struct McpToken {
    pub jti: String,
    pub uid: String,
    pub scopes: Vec<String>,
    pub runbook_refs: Option<Vec<String>>,
    pub mcp_sets: Option<Vec<String>>,
    pub expires_at: DateTime<Utc>,
}

/// The newest valid tokens with the scope `mcp`.
pub async fn for_mcp(pool: &PgPool, tenant: &str, limit: i64) -> Result<Vec<McpToken>> {
    sqlx::query_as(
        "SELECT jti, uid, scopes, runbook_refs, mcp_sets, expires_at FROM access_tokens
          WHERE tenant_id = $1 AND 'mcp' = ANY(scopes) AND revoked_at IS NULL
            AND expires_at > now()
          ORDER BY issued_at DESC LIMIT $2",
    )
    .bind(tenant)
    .bind(limit)
    .fetch_all(pool)
    .await
    .map_err(storage_err)
}

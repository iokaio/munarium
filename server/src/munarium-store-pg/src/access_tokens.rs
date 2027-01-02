// SPDX-License-Identifier: Apache-2.0
//! The record of an issued capability token. It never holds the token itself.

use crate::reports::CURSOR_TS_SQL;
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

/// A record for a list.
#[derive(sqlx::FromRow)]
pub struct Token {
    pub jti: String,
    pub uid: String,
    pub access_level: i32,
    pub compartments: Vec<String>,
    pub scopes: Vec<String>,
    pub runbook_refs: Option<Vec<String>>,
    pub mcp_sets: Option<Vec<String>>,
    pub issued_by: String,
    pub issued_at: String,
    pub expires_at: String,
    pub revoked_at: Option<String>,
}

#[derive(sqlx::FromRow)]
struct Dated {
    #[sqlx(flatten)]
    token: Token,
    at: String,
}

/// Which records to read, the newest first.
#[derive(Clone, Copy)]
pub struct Tokens<'a> {
    pub pool: &'a PgPool,
    pub tenant: &'a str,
    pub uid: Option<&'a str>,
    /// Neither expired nor revoked.
    pub active: bool,
}

impl Tokens<'_> {
    pub async fn list(&self, limit: i64) -> Result<Vec<Token>> {
        sqlx::query_as(
            "SELECT jti, uid, access_level, compartments, scopes, runbook_refs, mcp_sets,
                issued_by, issued_at::text, expires_at::text, revoked_at::text
           FROM access_tokens
          WHERE tenant_id = $1
            AND ($2::text IS NULL OR uid = $2)
            AND (NOT $3 OR (revoked_at IS NULL AND expires_at > now()))
          ORDER BY access_tokens.issued_at DESC LIMIT $4",
        )
        .bind(self.tenant)
        .bind(self.uid)
        .bind(self.active)
        .bind(limit)
        .fetch_all(self.pool)
        .await
        .map_err(storage_err)
    }

    /// The records before this time and ID, each with its time for a cursor.
    pub async fn page(
        &self,
        before: Option<(DateTime<Utc>, &str)>,
        limit: i64,
    ) -> Result<Vec<(Token, String)>> {
        let rows: Vec<Dated> = sqlx::query_as(&format!(
            "SELECT jti, uid, access_level, compartments, scopes, runbook_refs, mcp_sets,
                issued_by, issued_at::text, expires_at::text, revoked_at::text,
                to_char(issued_at AT TIME ZONE 'UTC', {CURSOR_TS_SQL}) AS at
           FROM access_tokens
          WHERE tenant_id = $1
            AND ($2::text IS NULL OR uid = $2)
            AND (NOT $3 OR (revoked_at IS NULL AND expires_at > now()))
            AND ($4::timestamptz IS NULL OR (issued_at, jti) < ($4, $5::text))
          ORDER BY access_tokens.issued_at DESC, access_tokens.jti DESC LIMIT $6"
        ))
        .bind(self.tenant)
        .bind(self.uid)
        .bind(self.active)
        .bind(before.map(|c| c.0))
        .bind(before.map(|c| c.1))
        .bind(limit)
        .fetch_all(self.pool)
        .await
        .map_err(storage_err)?;
        Ok(rows.into_iter().map(|r| (r.token, r.at)).collect())
    }

    pub async fn count(&self) -> Result<i64> {
        sqlx::query_scalar(
            "SELECT count(*) FROM (SELECT FROM access_tokens
          WHERE tenant_id = $1
            AND ($2::text IS NULL OR uid = $2)
            AND (NOT $3 OR (revoked_at IS NULL AND expires_at > now()))
          LIMIT $4) AS matching",
        )
        .bind(self.tenant)
        .bind(self.uid)
        .bind(self.active)
        .bind(crate::reports::COUNTED + 1)
        .fetch_one(self.pool)
        .await
        .map_err(storage_err)
    }
}

pub async fn find(pool: &PgPool, tenant: &str, jti: &str) -> Result<Option<Token>> {
    sqlx::query_as(
        "SELECT jti, uid, access_level, compartments, scopes, runbook_refs, mcp_sets,
                issued_by, issued_at::text, expires_at::text, revoked_at::text
           FROM access_tokens
          WHERE tenant_id = $1 AND jti = $2",
    )
    .bind(tenant)
    .bind(jti)
    .fetch_optional(pool)
    .await
    .map_err(storage_err)
}

/// Whether a token is in the record, and whether it was revoked.
pub enum Revocation {
    Unknown,
    Valid,
    Revoked,
}

pub async fn revocation(db: impl PgExecutor<'_>, tenant: &str, jti: &str) -> Result<Revocation> {
    let revoked: Option<Option<DateTime<Utc>>> = sqlx::query_scalar(
        "SELECT revoked_at FROM access_tokens WHERE tenant_id = $1 AND jti = $2",
    )
    .bind(tenant)
    .bind(jti)
    .fetch_optional(db)
    .await
    .map_err(storage_err)?;
    Ok(match revoked {
        None => Revocation::Unknown,
        Some(None) => Revocation::Valid,
        Some(Some(_)) => Revocation::Revoked,
    })
}

/// Revoke a token. A token that was revoked keeps its time. False if there is
/// no such token.
pub async fn revoke(pool: &PgPool, tenant: &str, jti: &str) -> Result<bool> {
    let updated = sqlx::query(
        "UPDATE access_tokens SET revoked_at = COALESCE(revoked_at, now())
          WHERE tenant_id = $1 AND jti = $2",
    )
    .bind(tenant)
    .bind(jti)
    .execute(pool)
    .await
    .map_err(storage_err)?;
    Ok(updated.rows_affected() > 0)
}

/// Revoke a token that is not revoked yet. True if this call revoked it.
pub async fn revoke_once(db: impl PgExecutor<'_>, tenant: &str, jti: &str) -> Result<bool> {
    let updated = sqlx::query(
        "UPDATE access_tokens SET revoked_at = now()
          WHERE tenant_id = $1 AND jti = $2 AND revoked_at IS NULL",
    )
    .bind(tenant)
    .bind(jti)
    .execute(db)
    .await
    .map_err(storage_err)?;
    Ok(updated.rows_affected() == 1)
}

/// The rights that a presented token carries.
pub struct Carried<'a> {
    pub jti: &'a str,
    pub uid: &'a str,
    pub access_level: i32,
    pub compartments: &'a [String],
    pub scopes: &'a [String],
    pub runbooks: Option<&'a [String]>,
    pub mcp_sets: Option<&'a [String]>,
}

/// Locks an issued token against a revocation while it is valid and was issued
/// with exactly these rights. The value is the application it belongs to. The
/// caller maps the driver error.
pub async fn lock_valid(
    db: impl PgExecutor<'_>,
    tenant: &str,
    token: &Carried<'_>,
) -> sqlx::Result<Option<Option<String>>> {
    sqlx::query_scalar(
        "SELECT application_id FROM access_tokens WHERE tenant_id=$1 AND jti=$2
        AND uid=$3 AND revoked_at IS NULL AND expires_at>clock_timestamp()
        AND access_level=$4 AND compartments=$5 AND scopes=$6 AND runbook_refs IS NOT DISTINCT FROM $7::text[]
        AND mcp_sets IS NOT DISTINCT FROM $8::text[] FOR SHARE",
    )
    .bind(tenant)
    .bind(token.jti)
    .bind(token.uid)
    .bind(token.access_level)
    .bind(token.compartments)
    .bind(token.scopes)
    .bind(token.runbooks)
    .bind(token.mcp_sets)
    .fetch_optional(db)
    .await
}

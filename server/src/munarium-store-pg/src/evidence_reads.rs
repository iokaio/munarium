// SPDX-License-Identifier: Apache-2.0
//! The recorded reads of evidence rows, for totals over the whole history of a
//! tenant. The functions return the error of the driver, because the caller
//! tells a query that was stopped from one that failed.

use sqlx::{PgConnection, PgPool};
use tokio_stream::StreamExt as _;

/// One read of rows with the MCP call that made it, if one is recorded, and
/// the kind of the artifact.
#[derive(sqlx::FromRow)]
pub struct RowRead {
    pub tenant_id: String,
    pub evidence_id: String,
    pub artifact_kind: String,
    pub access_uid: String,
    pub access_kind: String,
    pub access_outcome: String,
    pub row_from: Option<i64>,
    pub row_limit: Option<i64>,
    pub mcp_invocation_id: Option<String>,
    pub invocation_tenant_id: Option<String>,
    pub invocation_uid: Option<String>,
    pub token_jti: Option<String>,
    pub tool: Option<String>,
    pub invocation_outcome: Option<String>,
    pub evidence_table_rows: Option<i64>,
}

/// Limit the statements of this transaction and give the number of its
/// backend for [`stop`]. A stricter limit of the database or its role is kept.
pub async fn limit(db: &mut PgConnection, millis: i64) -> sqlx::Result<i32> {
    let (backend, _): (i32, String) = sqlx::query_as(
        "SELECT pg_backend_pid(),
                set_config('statement_timeout',
                           LEAST(NULLIF(setting::bigint, 0), $1)::text, true)
           FROM pg_settings WHERE name = 'statement_timeout'",
    )
    .bind(millis)
    .fetch_one(db)
    .await?;
    Ok(backend)
}

/// Ask PostgreSQL to end the query of a backend.
pub async fn stop(pool: &PgPool, backend: i32) -> sqlx::Result<()> {
    sqlx::query("SELECT pg_cancel_backend($1)")
        .bind(backend)
        .execute(pool)
        .await?;
    Ok(())
}

/// Give every permitted read to `each`, ordered by token, evidence and first
/// row, one at a time.
pub async fn for_each(
    db: &mut PgConnection,
    tenant: &str,
    mut each: impl FnMut(RowRead),
) -> sqlx::Result<()> {
    let mut rows = sqlx::query_as::<_, RowRead>(
        "SELECT a.tenant_id,
                a.evidence_id,
                COALESCE(e.kind, '') AS artifact_kind,
                a.uid AS access_uid,
                a.kind AS access_kind,
                a.outcome AS access_outcome,
                a.row_from,
                a.row_limit,
                a.mcp_invocation_id,
                i.tenant_id AS invocation_tenant_id,
                i.uid AS invocation_uid,
                i.token_jti,
                i.tool,
                i.outcome AS invocation_outcome,
                i.evidence_table_rows
           FROM evidence_access a
           LEFT JOIN mcp_invocations i
             ON i.tenant_id = a.tenant_id
            AND i.invocation_id = a.mcp_invocation_id
           LEFT JOIN evidence_artifacts e
             ON e.tenant_id = a.tenant_id
            AND e.evidence_id = a.evidence_id
          WHERE a.tenant_id = $1
            AND a.kind = 'rows'
            AND a.outcome = 'ok'
          ORDER BY i.token_jti, a.evidence_id, a.row_from",
    )
    .bind(tenant)
    .fetch(db);
    while let Some(row) = rows.next().await {
        each(row?);
    }
    Ok(())
}

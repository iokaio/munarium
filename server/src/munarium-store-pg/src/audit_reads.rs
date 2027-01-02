// SPDX-License-Identifier: Apache-2.0
//! Reads of what a tenant did: the record of one turn, and lists of metadata.
//! No function here returns a body of a request, a token or an argument.

use crate::storage_err;
use chrono::{DateTime, Utc};
use munarium_core::Result;
use serde_json::Value;
use sqlx::PgPool;

/// Who reads the record of a turn.
pub struct Reader<'a> {
    pub uid: &'a str,
    pub token_jti: Option<&'a str>,
}

/// Record a read before it happens.
pub async fn record(
    pool: &PgPool,
    tenant: &str,
    reader: Reader<'_>,
    session: &str,
    ordinal: i32,
) -> Result<()> {
    sqlx::query(
        "INSERT INTO audit_trace_reads (tenant_id,uid,token_jti,session_id,ordinal)
         VALUES ($1,$2,$3,$4,$5)",
    )
    .bind(tenant)
    .bind(reader.uid)
    .bind(reader.token_jti)
    .bind(session)
    .bind(ordinal)
    .execute(pool)
    .await
    .map_err(storage_err)?;
    Ok(())
}

/// A turn as it was stored, with the application and the MCP call that asked.
#[derive(sqlx::FromRow)]
pub struct Turn {
    pub uid: String,
    pub created_at: DateTime<Utc>,
    pub query: String,
    pub collections_searched: Vec<String>,
    pub hits: Value,
    pub envelope: Value,
    pub completion: Option<Value>,
    pub hierarchy: Option<Value>,
    pub runbook_ref: String,
    pub invocation_id: Option<String>,
    pub tool_set: Option<String>,
    pub tool_set_version: Option<i64>,
    pub protocol_version: Option<String>,
    pub outcome: Option<String>,
    pub client_name: Option<String>,
    pub application_id: Option<String>,
    pub grant_subject: Option<String>,
    pub grant_kind: Option<String>,
    pub grant_purpose: Option<String>,
    pub grant_revision: Option<i64>,
}

/// An operation key can be pruned. New turns keep the admitting id. A
/// historical link requires an exact match, never proximity in time.
pub async fn turn(
    pool: &PgPool,
    tenant: &str,
    session: &str,
    ordinal: i32,
) -> Result<Option<Turn>> {
    sqlx::query_as(
        "SELECT t.uid, t.created_at, t.query, t.collections_searched, t.hits,
                t.envelope, t.completion, t.hierarchy, s.runbook_ref,
                i.invocation_id, i.tool_set, i.tool_set_version, i.protocol_version,
                i.outcome, i.client_name, a.application_id, coalesce(a.grant_subject,a.application_id) AS grant_subject,
                a.grant_kind, a.grant_purpose, a.grant_revision
           FROM session_turns t
           LEFT JOIN access_tokens a ON a.tenant_id=t.tenant_id AND a.jti=t.application_jti AND a.uid=t.uid
           JOIN sessions s ON s.tenant_id=t.tenant_id AND s.id=t.session_id AND s.uid=t.uid
           LEFT JOIN mcp_invocations i ON i.tenant_id=t.tenant_id AND i.uid=t.uid
                AND i.tool='ask' AND i.form='execute'
                AND i.invocation_id=COALESCE(t.mcp_invocation_id,
                    (SELECT min(o.invocation_id) FROM mcp_operations o
                      WHERE o.tenant_id=t.tenant_id AND o.session_id=t.session_id
                        AND o.uid=t.uid AND o.turn_ordinal=t.ordinal AND o.tool='ask'
                     HAVING count(*)=1))
          WHERE t.tenant_id=$1 AND t.session_id=$2 AND t.ordinal=$3",
    )
    .bind(tenant)
    .bind(session)
    .bind(ordinal)
    .fetch_optional(pool)
    .await
    .map_err(storage_err)
}

/// Access level and compartments of those of these artifacts that are
/// committed, not expired and not removed.
pub async fn evidence_access(
    pool: &PgPool,
    tenant: &str,
    ids: &[&str],
) -> Result<Vec<(i32, Vec<String>)>> {
    sqlx::query_as(
        "SELECT access_level, compartments FROM evidence_artifacts
              WHERE tenant_id=$1 AND evidence_id=ANY($2)
                AND state='committed' AND purged_at IS NULL
                AND (expires_at IS NULL OR expires_at>now())",
    )
    .bind(tenant)
    .bind(ids)
    .fetch_all(pool)
    .await
    .map_err(storage_err)
}

/// The lists hold only public metadata. Neither interaction bodies nor the
/// literal request path, operation arguments or token material are read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum List {
    Interactions,
    McpCalls,
    Tokens,
}

#[derive(Default)]
pub struct Filter<'a> {
    pub uid: Option<&'a str>,
    pub from: Option<DateTime<Utc>>,
    pub to: Option<DateTime<Utc>>,
    /// The HTTP status. The other lists have none and are then empty.
    pub status: Option<i32>,
    /// Time and ID of the last entry that was read.
    pub after: Option<(DateTime<Utc>, &'a str)>,
    pub limit: i64,
}

/// Time, ID and content of each entry, the newest first.
pub async fn list(
    pool: &PgPool,
    tenant: &str,
    list: List,
    filter: Filter<'_>,
) -> Result<Vec<(DateTime<Utc>, String, Value)>> {
    let (table, when, id, columns) = match list {
        List::Interactions => (
            "interactions",
            "created_at",
            "id",
            "id, uid, application_id, grant_subject, session_id, request_id, plane, route_template, runbook_ref,
             status, latency_ms, created_at",
        ),
        List::McpCalls => (
            "mcp_invocations",
            "admitted_at",
            "invocation_id",
            "invocation_id, uid, request_id, client_name, tool, tool_set, tool_set_version,
             tool_set_source, form, protocol_version, original_invocation_id, admitted_at,
             outcome, outcome_status",
        ),
        List::Tokens => (
            "access_tokens",
            "issued_at",
            "jti",
            "jti, uid, scopes, mcp_sets, issued_at, expires_at, revoked_at",
        ),
    };
    let status = if list == List::Interactions {
        "status"
    } else {
        "NULL::integer"
    };
    let sql = format!(
        "SELECT page.{when},page.{id},to_jsonb(page) FROM
     (SELECT {columns} FROM {table}
       WHERE tenant_id=$1 AND ($2::text IS NULL OR uid=$2)
       AND ($3::timestamptz IS NULL OR {when}>=$3)
       AND ($4::timestamptz IS NULL OR {when}<$4)
       AND ($5::integer IS NULL OR {status}=$5)
       AND ($6::timestamptz IS NULL OR ({when},{id})<($6,$7))
       ORDER BY {when} DESC,{id} DESC LIMIT $8) page ORDER BY page.{when} DESC,page.{id} DESC"
    );
    sqlx::query_as(&sql)
        .bind(tenant)
        .bind(filter.uid)
        .bind(filter.from)
        .bind(filter.to)
        .bind(filter.status)
        .bind(filter.after.map(|k| k.0))
        .bind(filter.after.map(|k| k.1))
        .bind(filter.limit)
        .fetch_all(pool)
        .await
        .map_err(storage_err)
}

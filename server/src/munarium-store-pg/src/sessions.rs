// SPDX-License-Identifier: Apache-2.0
//! Research sessions. Their turns are in [`crate::session_turns`].

use crate::reports::CURSOR_TS_SQL;
use crate::storage_err;
use chrono::{DateTime, Utc};
use munarium_core::Result;
use sqlx::{PgExecutor, PgPool};

pub struct NewSession<'a> {
    pub id: &'a str,
    pub uid: &'a str,
    pub runbook_ref: &'a str,
    /// The capability token that opened it, if it was one.
    pub token_jti: Option<&'a str>,
    pub access_level: i32,
    pub compartments: &'a [String],
}

pub async fn create(pool: &PgPool, tenant: &str, new: &NewSession<'_>) -> Result<()> {
    sqlx::query(
        "INSERT INTO sessions
            (tenant_id, id, uid, runbook_ref, token_jti, access_level, compartments)
         VALUES ($1,$2,$3,$4,$5,$6,$7)",
    )
    .bind(tenant)
    .bind(new.id)
    .bind(new.uid)
    .bind(new.runbook_ref)
    .bind(new.token_jti)
    .bind(new.access_level)
    .bind(new.compartments)
    .execute(pool)
    .await
    .map_err(storage_err)?;
    Ok(())
}

/// Who owns a session and what it covers.
#[derive(sqlx::FromRow)]
pub struct Session {
    pub uid: String,
    pub runbook_ref: String,
    pub access_level: i32,
    pub compartments: Vec<String>,
}

pub async fn find(pool: &PgPool, tenant: &str, id: &str) -> Result<Option<Session>> {
    sqlx::query_as(
        "SELECT uid, runbook_ref, access_level, compartments
           FROM sessions WHERE tenant_id = $1 AND id = $2",
    )
    .bind(tenant)
    .bind(id)
    .fetch_optional(pool)
    .await
    .map_err(storage_err)
}

/// A session with its state and its start.
#[derive(sqlx::FromRow)]
pub struct Header {
    #[sqlx(flatten)]
    pub session: Session,
    pub state: String,
    pub created_at: String,
}

pub async fn header(pool: &PgPool, tenant: &str, id: &str) -> Result<Option<Header>> {
    sqlx::query_as(
        "SELECT uid, runbook_ref, access_level, compartments, state, created_at::text
           FROM sessions WHERE tenant_id = $1 AND id = $2",
    )
    .bind(tenant)
    .bind(id)
    .fetch_optional(pool)
    .await
    .map_err(storage_err)
}

/// Closes an open session. Any other one stays as it is.
pub async fn close(pool: &PgPool, tenant: &str, id: &str) -> Result<()> {
    sqlx::query(
        "UPDATE sessions SET state = 'closed'
          WHERE tenant_id = $1 AND id = $2 AND state = 'open'",
    )
    .bind(tenant)
    .bind(id)
    .execute(pool)
    .await
    .map_err(storage_err)?;
    Ok(())
}

/// One session for a list. `turns` is the number of the last turn: turns are
/// numbered from 1 without a gap.
#[derive(sqlx::FromRow)]
pub struct Summary {
    pub id: String,
    pub uid: String,
    pub runbook_ref: String,
    pub state: String,
    pub access_level: i32,
    pub compartments: Vec<String>,
    pub created_at: String,
    pub last_turn_at: Option<String>,
    pub turns: i64,
    /// The time of the last activity, as the list cursor contains it.
    pub cursor: String,
}

/// Sessions in this state, or in any, the newest activity first, from the
/// cursor on.
pub async fn page(
    db: impl PgExecutor<'_>,
    tenant: &str,
    state: Option<&str>,
    before: Option<(DateTime<Utc>, &str)>,
    rows: i64,
) -> Result<Vec<Summary>> {
    sqlx::query_as(&format!(
        "SELECT s.id, s.uid, s.runbook_ref, s.state, s.access_level, s.compartments,
                s.created_at::text, s.last_turn_at::text,
                (SELECT COALESCE(MAX(t.ordinal), 0)::bigint FROM session_turns t
                  WHERE t.tenant_id = s.tenant_id AND t.session_id = s.id) AS turns,
                to_char(COALESCE(s.last_turn_at, s.created_at) AT TIME ZONE 'UTC', {CURSOR_TS_SQL}) AS cursor
           FROM sessions s
          WHERE s.tenant_id = $1 AND ($2::text IS NULL OR s.state = $2)
            AND ($4::timestamptz IS NULL
                 OR (COALESCE(s.last_turn_at, s.created_at), s.id) < ($4, $5::text))
          ORDER BY COALESCE(s.last_turn_at, s.created_at) DESC, s.id DESC LIMIT $3"
    ))
    .bind(tenant)
    .bind(state)
    .bind(rows)
    .bind(before.map(|c| c.0))
    .bind(before.map(|c| c.1))
    .fetch_all(db)
    .await
    .map_err(storage_err)
}

pub async fn count(db: impl PgExecutor<'_>, tenant: &str, state: Option<&str>) -> Result<i64> {
    sqlx::query_scalar(
        "SELECT count(*) FROM (SELECT FROM sessions
          WHERE tenant_id = $1 AND ($2::text IS NULL OR state = $2)
          LIMIT $3) AS matching",
    )
    .bind(tenant)
    .bind(state)
    .bind(crate::reports::COUNTED + 1)
    .fetch_one(db)
    .await
    .map_err(storage_err)
}

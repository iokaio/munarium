// SPDX-License-Identifier: Apache-2.0
//! Recorded turns of research sessions.

use munarium_core::Result;
use serde::de::DeserializeOwned;
use serde_json::Value;
use sqlx::postgres::PgArguments;
use sqlx::query::Query;
use sqlx::types::Json;
use sqlx::{PgExecutor, PgPool, Postgres, Row};

/// A turn to record. It gets its number from its session.
pub struct NewTurn<'a> {
    pub tenant: &'a str,
    pub session: &'a str,
    pub uid: &'a str,
    pub query: &'a str,
    /// The names of the collections that were searched.
    pub collections: &'a [String],
    pub hits: Value,
    pub envelopes: Value,
    pub completion: Option<Value>,
    pub hierarchy: Option<Value>,
    pub skipped: Value,
    pub mcp_invocation: Option<String>,
    pub application_jti: Option<&'a str>,
}

/// Binds $1 to $12.
fn insert<'q>(sql: &'q str, turn: &'q NewTurn<'q>) -> Query<'q, Postgres, PgArguments> {
    sqlx::query(sql)
        .bind(turn.tenant)
        .bind(turn.session)
        .bind(turn.uid)
        .bind(turn.query)
        .bind(turn.collections)
        .bind(&turn.hits)
        .bind(&turn.envelopes)
        .bind(&turn.completion)
        .bind(&turn.hierarchy)
        .bind(&turn.skipped)
        .bind(&turn.mcp_invocation)
        .bind(turn.application_jti)
}

/// Record a turn and return its number, or None if the session is gone. The
/// update locks the session, so that turns at the same time wait for each
/// other here and each one continues from the number of the one before it. The
/// recorded turns count as well: an older Server or a session from before the
/// column does not keep `last_ordinal`.
///
/// A 1.6 Server does not take that lock, so it can take the same number while
/// both versions run. The turn then tries again with the next one.
pub async fn record(pool: &PgPool, turn: &NewTurn<'_>) -> sqlx::Result<Option<i32>> {
    const RETRIES: u32 = 9;
    for _ in 0..RETRIES {
        match record_once(pool, turn).await {
            Err(sqlx::Error::Database(e)) if e.is_unique_violation() => {}
            result => return result,
        }
    }
    record_once(pool, turn).await
}

async fn record_once(pool: &PgPool, turn: &NewTurn<'_>) -> sqlx::Result<Option<i32>> {
    let statement = insert(
        "WITH numbered AS (
             UPDATE sessions
                SET last_turn_at = now(),
                    last_ordinal = GREATEST(last_ordinal, 0,
                        (SELECT MAX(ordinal) FROM session_turns
                          WHERE tenant_id = $1 AND session_id = $2)) + 1
              WHERE tenant_id = $1 AND id = $2
          RETURNING last_ordinal
         )
         INSERT INTO session_turns
                (tenant_id, session_id, ordinal, uid, query, collections_searched,
                 hits, envelope, completion, hierarchy, skipped, mcp_invocation_id, application_jti)
         SELECT $1, $2, last_ordinal, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12
           FROM numbered
         RETURNING ordinal",
        turn,
    );
    if crate::audit_split::receipts::current().is_none() {
        return statement
            .fetch_optional(pool)
            .await?
            .map(|row| row.try_get(0))
            .transpose();
    }
    let mut tx = pool.begin().await?;
    let ordinal: Option<i32> = statement
        .fetch_optional(&mut *tx)
        .await?
        .map(|row| row.try_get(0))
        .transpose()?;
    if let Some(n) = ordinal {
        crate::audit_split::receipts::record(
            &mut tx,
            turn.tenant,
            &format!("turn:{}:{n}", turn.session),
            "turn",
        )
        .await?;
    }
    tx.commit().await?;
    Ok(ordinal)
}

/// Record turn 1 of a session of this user and runbook that is open and has no
/// turn yet. False if it is not such a session any more. Like `record`, this
/// locks the session before it writes the turn.
pub async fn record_first(
    conn: &mut sqlx::PgConnection,
    turn: &NewTurn<'_>,
    runbook: Option<&str>,
) -> sqlx::Result<bool> {
    let done = insert(
        "WITH first AS (
             UPDATE sessions
                SET last_turn_at = clock_timestamp(), last_ordinal = 1
              WHERE tenant_id = $1 AND id = $2 AND uid = $3 AND state = 'open'
                AND runbook_ref = $13 AND last_turn_at IS NULL
                AND NOT EXISTS (SELECT FROM session_turns
                                 WHERE tenant_id = $1 AND session_id = $2)
          RETURNING last_ordinal
         )
         INSERT INTO session_turns
                (tenant_id, session_id, ordinal, uid, query, collections_searched,
                 hits, envelope, completion, hierarchy, skipped, mcp_invocation_id, application_jti)
         SELECT $1, $2, last_ordinal, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12
           FROM first
         ON CONFLICT DO NOTHING",
        turn,
    )
    .bind(runbook)
    .execute(&mut *conn)
    .await?;
    if done.rows_affected() == 1 && crate::audit_split::receipts::current().is_some() {
        crate::audit_split::receipts::record(
            conn,
            turn.tenant,
            &format!("turn:{}:1", turn.session),
            "turn",
        )
        .await?;
    }
    Ok(done.rows_affected() == 1)
}

/// The memory version of each fact layer behind one recorded turn, or behind
/// all turns of the session. None stands for a layer without a version.
pub async fn fact_versions(
    pool: &PgPool,
    tenant: &str,
    session: &str,
    ordinal: Option<i32>,
) -> sqlx::Result<Vec<Option<String>>> {
    sqlx::query_scalar(
        "SELECT DISTINCT layer->>'memory_version'
           FROM session_turns
          CROSS JOIN LATERAL jsonb_array_elements(hierarchy->'layers') AS layer
          WHERE tenant_id=$1 AND session_id=$2 AND ($3::int IS NULL OR ordinal=$3)
            AND layer->>'block'='fact_slice'",
    )
    .bind(tenant)
    .bind(session)
    .bind(ordinal)
    .fetch_all(pool)
    .await
}

/// The evidence layers of the first turn, as they were recorded.
pub async fn first_hierarchy(
    conn: &mut sqlx::PgConnection,
    tenant: &str,
    session: Option<&str>,
) -> sqlx::Result<Option<Value>> {
    sqlx::query_scalar(
        "SELECT hierarchy FROM session_turns
          WHERE tenant_id=$1 AND session_id=$2 AND ordinal=1",
    )
    .bind(tenant)
    .bind(session)
    .fetch_one(conn)
    .await
}

pub async fn any(db: impl PgExecutor<'_>, tenant: &str, session: &str) -> sqlx::Result<bool> {
    sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM session_turns WHERE tenant_id=$1 AND session_id=$2)",
    )
    .bind(tenant)
    .bind(session)
    .fetch_one(db)
    .await
}

/// What a caller holds of the first turn of a session.
pub struct FirstTurn<'a> {
    pub uid: &'a str,
    pub query: &'a str,
    pub hits: &'a Value,
    pub envelopes: &'a Value,
    pub text: Option<&'a str>,
    pub statement_support: Option<&'a Value>,
    pub multi_collection: Option<&'a Value>,
}

/// Whether the first turn is recorded exactly so. Locks it if it is.
pub async fn lock_first(
    db: impl PgExecutor<'_>,
    tenant: &str,
    session: &str,
    turn: &FirstTurn<'_>,
) -> sqlx::Result<bool> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT FROM session_turns WHERE tenant_id=$1
                AND session_id=$2 AND ordinal=1 AND uid=$3 AND query=$4 AND hits=$5 AND envelope=$6
                AND completion->>'text'=$7 AND completion->'statement_support' IS NOT DISTINCT FROM $8::jsonb
                AND completion->'multi_collection' IS NOT DISTINCT FROM $9::jsonb FOR SHARE)",
    )
    .bind(tenant)
    .bind(session)
    .bind(turn.uid)
    .bind(turn.query)
    .bind(turn.hits)
    .bind(turn.envelopes)
    .bind(turn.text)
    .bind(turn.statement_support)
    .bind(turn.multi_collection)
    .fetch_one(db)
    .await
}

/// One recorded turn as the session routes show it. The caller names the types
/// of the stored JSON: `V` for hits, envelopes and answer, `S` for the list of
/// skipped collections.
#[derive(sqlx::FromRow)]
pub struct Recorded<V, S> {
    pub ordinal: i32,
    pub query: String,
    pub collections_searched: Vec<String>,
    pub hits: Json<V>,
    pub envelope: Json<V>,
    pub completion: Option<Json<V>>,
    pub created_at: String,
    pub skipped: Option<Json<S>>,
}

/// Turns after this number, all of them without a limit.
pub async fn after<V, S>(
    pool: &PgPool,
    tenant: &str,
    session: &str,
    ordinal: i64,
    limit: Option<i64>,
) -> Result<Vec<Recorded<V, S>>>
where
    V: DeserializeOwned + Send + Unpin + 'static,
    S: DeserializeOwned + Send + Unpin + 'static,
{
    sqlx::query_as(
        "SELECT ordinal, query, collections_searched, hits, envelope, completion, created_at::text,
                skipped
           FROM session_turns
          WHERE tenant_id = $1 AND session_id = $2 AND ordinal > $3
          ORDER BY ordinal LIMIT $4",
    )
    .bind(tenant)
    .bind(session)
    .bind(ordinal)
    .bind(limit)
    .fetch_all(pool)
    .await
    .map_err(crate::storage_err)
}

/// Turns from this number on, or this turn only.
pub async fn from<V, S>(
    pool: &PgPool,
    tenant: &str,
    session: &str,
    ordinal: i32,
    only: bool,
    limit: i64,
) -> Result<Vec<Recorded<V, S>>>
where
    V: DeserializeOwned + Send + Unpin + 'static,
    S: DeserializeOwned + Send + Unpin + 'static,
{
    sqlx::query_as(
        "SELECT ordinal, query, collections_searched, hits, envelope, completion, created_at::text,
                skipped
           FROM session_turns
          WHERE tenant_id = $1 AND session_id = $2 AND ordinal >= $3
            AND ($5 = false OR ordinal = $3)
          ORDER BY ordinal LIMIT $4",
    )
    .bind(tenant)
    .bind(session)
    .bind(ordinal)
    .bind(limit)
    .bind(only)
    .fetch_all(pool)
    .await
    .map_err(crate::storage_err)
}

/// Whether every recorded turn searched and skipped only these collections.
pub async fn within(
    pool: &PgPool,
    tenant: &str,
    session: &str,
    collections: &[String],
) -> Result<bool> {
    sqlx::query_scalar(
        "SELECT NOT EXISTS (
            SELECT 1 FROM session_turns
             WHERE tenant_id=$1 AND session_id=$2
               AND (NOT (collections_searched <@ $3::text[])
                    OR EXISTS (SELECT 1 FROM jsonb_array_elements(skipped) AS item
                               WHERE (item->>'collection' = ANY($3)) IS NOT TRUE)))",
    )
    .bind(tenant)
    .bind(session)
    .bind(collections)
    .fetch_one(pool)
    .await
    .map_err(crate::storage_err)
}

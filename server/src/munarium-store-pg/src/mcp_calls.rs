// SPDX-License-Identifier: Apache-2.0
//! The records of MCP tool calls: the admission of each call, its outcome,
//! and the operation keys with their receipts.
//!
//! Server creates the invocation ID of a call, so statements that find a call
//! by this ID need no tenant. The database clock alone decides about the
//! validity of keys and about deadlines.

use crate::{budget::token_total, storage_err};
use chrono::{DateTime, Utc};
use munarium_core::Result;
use serde_json::Value;
use sqlx::{types::Json, PgConnection, PgPool};

/// What is known of a call before it runs. Without content: no argument, no
/// credential and no retrieved text.
#[derive(Debug, Clone)]
pub struct Admission {
    pub client_name: Option<String>,
    pub invocation_id: String,
    pub tenant_id: String,
    pub uid: String,
    pub token_jti: String,
    pub request_id: String,
    pub tool: &'static str,
    pub protocol_version: &'static str,
    /// `read`, `execute`, `recover` or `compute_run`.
    pub form: &'static str,
    pub instance_id: String,
    pub tool_set: String,
    pub tool_set_version: i64,
    pub tool_set_source: &'static str,
}

/// A key that the caller chose for one operation. Its expiry never changes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OperationKey {
    pub id: String,
    pub expires_at: DateTime<Utc>,
}

/// A call that carries a key.
pub struct KeyedRequest<'a> {
    pub key: &'a OperationKey,
    /// The digest of the arguments and the resources of an execution. `None`
    /// asks for the receipt only.
    pub execute: Option<(&'a str, &'a Value)>,
    pub max_validity_secs: u64,
    pub deadline_secs: u64,
}

/// Why a key cannot start work.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyProblem {
    /// It was used, and its row has been removed since.
    Spent,
    /// It came with another expiry before.
    ExpiryChanged,
    Expired,
    /// Its expiry lies too far ahead.
    TooLong,
    /// It expires before the work has to end.
    TooShort,
}

/// The result of an execution request.
#[derive(Debug)]
pub enum Claim {
    /// This call owns the key. Only it may run.
    Claimed,
    /// An earlier call of the same tenant, user and tool owns the key.
    Existing(Box<Operation>),
    Invalid(KeyProblem),
}

#[derive(Debug)]
pub enum Admitted {
    /// A call without a key.
    Read,
    Execute(Claim),
    /// The stored operation of a key, if there is one.
    Recover(Option<Box<Operation>>),
}

/// A stored operation, from which the receipt is made. Without a body.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Operation {
    pub tool: String,
    pub key_id: String,
    pub expires_at: DateTime<Utc>,
    pub args_digest: String,
    pub invocation_id: String,
    pub state: String,
    pub past_deadline: bool,
    #[sqlx(json)]
    pub resources: Value,
    pub http_status: Option<i32>,
    pub problem_type: Option<String>,
    pub session_id: Option<String>,
    pub turn_ordinal: Option<i32>,
    pub result_bytes: Option<i64>,
    pub result_too_large: bool,
}

/// Record a call, and for an execution lock and claim its key. The caller
/// owns the transaction. Nothing may run before its commit is confirmed.
pub async fn admit(
    db: &mut PgConnection,
    call: &Admission,
    keyed: Option<&KeyedRequest<'_>>,
) -> sqlx::Result<Admitted> {
    let Some(request) = keyed else {
        insert(db, call, None).await?;
        return Ok(Admitted::Read);
    };
    let existing = lock(db, call, &request.key.id).await?;
    let original = existing.as_ref().map(|o| o.invocation_id.as_str());
    let Some((digest, resources)) = request.execute else {
        insert(db, call, original).await?;
        return Ok(Admitted::Recover(existing));
    };
    let claim = match existing {
        // The same ID with another expiry is not this key.
        Some(o) if o.expires_at != request.key.expires_at => {
            insert(db, call, Some(&o.invocation_id)).await?;
            Claim::Invalid(KeyProblem::ExpiryChanged)
        }
        Some(o) => {
            insert(db, call, Some(&o.invocation_id)).await?;
            Claim::Existing(o)
        }
        None => {
            let problem = problem(db, call, request).await?;
            if problem.is_none() {
                claim(db, call, request, digest, resources).await?;
            }
            insert(db, call, None).await?;
            problem.map_or(Claim::Claimed, Claim::Invalid)
        }
    };
    Ok(Admitted::Execute(claim))
}

async fn insert(
    db: &mut PgConnection,
    call: &Admission,
    original: Option<&str>,
) -> sqlx::Result<()> {
    if call.form == "compute_run" {
        crate::compute::lock_run_admission(db, &call.invocation_id).await?;
    }
    sqlx::query(
        "INSERT INTO mcp_invocations
            (invocation_id, tenant_id, uid, token_jti, request_id, tool, protocol_version,
             form, original_invocation_id, instance_id, tool_set, tool_set_version, tool_set_source,client_name)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13,$14)",
    )
    .bind(&call.invocation_id)
    .bind(&call.tenant_id)
    .bind(&call.uid)
    .bind(&call.token_jti)
    .bind(&call.request_id)
    .bind(call.tool)
    .bind(call.protocol_version)
    .bind(call.form)
    .bind(original)
    .bind(&call.instance_id)
    .bind(&call.tool_set)
    .bind(call.tool_set_version)
    .bind(call.tool_set_source)
    .bind(&call.client_name)
    .execute(db)
    .await?;
    Ok(())
}

async fn lock(
    db: &mut PgConnection,
    call: &Admission,
    key: &str,
) -> sqlx::Result<Option<Box<Operation>>> {
    let Admission {
        tenant_id,
        uid,
        tool,
        ..
    } = call;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('mcp-op/' || $1, 0))")
        .bind(format!("{tenant_id}\u{1f}{uid}\u{1f}{tool}\u{1f}{key}"))
        .execute(&mut *db)
        .await?;
    sqlx::query_as(
        "SELECT tool, key_id, expires_at, args_digest, invocation_id, state,
                (now() > deadline_at) AS past_deadline, resources, http_status, problem_type,
                session_id, turn_ordinal, result_bytes, result_too_large
           FROM mcp_operations
          WHERE tenant_id = $1 AND uid = $2 AND tool = $3 AND key_id = $4",
    )
    .bind(tenant_id)
    .bind(uid)
    .bind(tool)
    .bind(key)
    .fetch_optional(db)
    .await
    .map(|row| row.map(Box::new))
}

/// What is wrong with a key that no stored operation has. Judged after the
/// wait for its lock.
async fn problem(
    db: &mut PgConnection,
    call: &Admission,
    request: &KeyedRequest<'_>,
) -> sqlx::Result<Option<KeyProblem>> {
    // A removed key stays used, so a new expiry cannot open it again.
    let spent: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM mcp_operation_tombstones
                        WHERE tenant_id = $1 AND uid = $2 AND tool = $3 AND key_id = $4)",
    )
    .bind(&call.tenant_id)
    .bind(&call.uid)
    .bind(call.tool)
    .bind(&request.key.id)
    .fetch_one(&mut *db)
    .await?;
    if spent {
        return Ok(Some(KeyProblem::Spent));
    }
    let (live, within, outlives): (bool, bool, bool) = sqlx::query_as(
        "SELECT now() < $1,
                $1 <= now() + make_interval(secs => $2),
                $1 >= now() + make_interval(secs => $3)",
    )
    .bind(request.key.expires_at)
    .bind(request.max_validity_secs as f64)
    .bind(request.deadline_secs as f64)
    .fetch_one(db)
    .await?;
    Ok(if !live {
        Some(KeyProblem::Expired)
    } else if !within {
        Some(KeyProblem::TooLong)
    } else if !outlives {
        Some(KeyProblem::TooShort)
    } else {
        None
    })
}

async fn claim(
    db: &mut PgConnection,
    call: &Admission,
    request: &KeyedRequest<'_>,
    digest: &str,
    resources: &Value,
) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO mcp_operations
            (tenant_id, uid, tool, key_id, expires_at, args_digest,
             invocation_id, state, deadline_at, resources)
         VALUES ($1, $2, $3, $4, $5, $6, $7, 'pending',
                 now() + make_interval(secs => $8), $9)",
    )
    .bind(&call.tenant_id)
    .bind(&call.uid)
    .bind(call.tool)
    .bind(&request.key.id)
    .bind(request.key.expires_at)
    .bind(digest)
    .bind(&call.invocation_id)
    .bind(request.deadline_secs as f64)
    .bind(Json(resources))
    .execute(db)
    .await?;
    Ok(())
}

/// Say that an admitted call never ran, where no outcome is known yet. The
/// second statement runs even if the first one failed.
pub async fn withhold(pool: &PgPool, invocation: &str) {
    let _ = sqlx::query(
        "UPDATE mcp_operations SET state = 'withheld', outcome_at = now()
          WHERE invocation_id = $1 AND state = 'pending'",
    )
    .bind(invocation)
    .execute(pool)
    .await;
    let _ = sqlx::query(
        "UPDATE mcp_invocations SET outcome = 'withheld', outcome_at = now()
          WHERE invocation_id = $1 AND outcome IS NULL",
    )
    .bind(invocation)
    .execute(pool)
    .await;
}

/// Record the start of a call. False if its key has expired since the
/// admission, and then nothing is recorded.
pub async fn start(pool: &PgPool, invocation: &str, key: Option<&OperationKey>) -> Result<bool> {
    if let Some(key) = key {
        let live: bool = sqlx::query_scalar("SELECT now() < $1")
            .bind(key.expires_at)
            .fetch_one(pool)
            .await
            .map_err(storage_err)?;
        if !live {
            return Ok(false);
        }
    }
    sqlx::query("UPDATE mcp_invocations SET dispatched_at = now() WHERE invocation_id = $1")
        .bind(invocation)
        .execute(pool)
        .await
        .map_err(storage_err)?;
    Ok(true)
}

/// Note the session that a pending operation opened. False if the operation
/// is no longer pending or has a session already.
pub async fn note_session(pool: &PgPool, invocation: &str, session: &str) -> Result<bool> {
    let updated = sqlx::query(
        "UPDATE mcp_operations SET session_id = $2
          WHERE invocation_id = $1 AND state = 'pending' AND session_id IS NULL",
    )
    .bind(invocation)
    .bind(session)
    .execute(pool)
    .await
    .map_err(storage_err)?;
    Ok(updated.rows_affected() == 1)
}

/// The known outcome of a call.
#[derive(Debug, Default, Clone)]
pub struct Outcome {
    /// `completed`, `refused`, `unknown`, `receipt`, `conflict` or `withheld`.
    pub outcome: &'static str,
    pub http_status: Option<i32>,
    pub problem_type: Option<String>,
    pub session_id: Option<String>,
    pub turn_ordinal: Option<i32>,
    pub result_bytes: Option<i64>,
    pub result_too_large: bool,
    /// The verified number of rows of a table, if the page fits the reply.
    /// Only evidence of kind `table` counts for reads of whole tables.
    pub evidence_table_rows: Option<i64>,
}

pub async fn record_outcome(pool: &PgPool, invocation: &str, o: &Outcome) -> Result<()> {
    sqlx::query(
        "UPDATE mcp_invocations
            SET outcome = $2, outcome_status = $3, outcome_at = now(),
                evidence_table_rows = $4
          WHERE invocation_id = $1",
    )
    .bind(invocation)
    .bind(o.outcome)
    .bind(o.http_status)
    .bind(o.evidence_table_rows)
    .execute(pool)
    .await
    .map_err(storage_err)?;
    Ok(())
}

/// Store what the receipt of a pending operation shows.
pub async fn record_receipt(pool: &PgPool, invocation: &str, o: &Outcome) -> Result<()> {
    let state = match o.outcome {
        "completed" | "refused" | "withheld" => o.outcome,
        _ => "unknown",
    };
    sqlx::query(
        "UPDATE mcp_operations
            SET state = $2, http_status = $3, problem_type = $4, session_id = COALESCE($5, session_id),
                turn_ordinal = $6, result_bytes = $7, result_too_large = $8,
                outcome_at = now()
          WHERE invocation_id = $1 AND state = 'pending'",
    )
    .bind(invocation)
    .bind(state)
    .bind(o.http_status)
    .bind(&o.problem_type)
    .bind(&o.session_id)
    .bind(o.turn_ordinal)
    .bind(o.result_bytes)
    .bind(o.result_too_large)
    .execute(pool)
    .await
    .map_err(storage_err)?;
    Ok(())
}

/// The model tokens of one call.
#[derive(Debug, Default)]
pub struct Spend {
    pub attempts: i64,
    pub settled: u128,
    /// Reserved, and not settled or uncertain.
    pub outstanding: u128,
}

pub async fn spend(pool: &PgPool, tenant: &str, invocation: &str) -> Result<Spend> {
    let (attempts, settled, outstanding): (i64, String, String) = sqlx::query_as(
        "SELECT count(*) FILTER (WHERE state <> 'released'),
                COALESCE(sum(settled_units) FILTER (WHERE state = 'settled'), 0)::text,
                COALESCE(sum(bound_units) FILTER (WHERE state IN ('reserved', 'uncertain')), 0)::text
           FROM mcp_token_attempts WHERE tenant_id = $1 AND invocation_id = $2",
    )
    .bind(tenant)
    .bind(invocation)
    .fetch_one(pool)
    .await
    .map_err(storage_err)?;
    Ok(Spend {
        attempts,
        settled: token_total(&settled)?,
        outstanding: token_total(&outstanding)?,
    })
}

/// Delete the keys of all tenants that expired more than `grace_secs` ago,
/// and keep the identity of each in the same statement, so that a late
/// request cannot open a removed key again. Other records stay.
pub async fn prune_keys(pool: &PgPool, grace_secs: u64) -> Result<u64> {
    let pruned = sqlx::query(
        "WITH gone AS (
             DELETE FROM mcp_operations
              WHERE expires_at < now() - make_interval(secs => $1)
          RETURNING tenant_id, uid, tool, key_id, expires_at)
         INSERT INTO mcp_operation_tombstones (tenant_id, uid, tool, key_id, expires_at)
         SELECT tenant_id, uid, tool, key_id, expires_at FROM gone
         ON CONFLICT (tenant_id, uid, tool, key_id) DO NOTHING",
    )
    .bind(grace_secs as f64)
    .execute(pool)
    .await
    .map_err(storage_err)?;
    Ok(pruned.rows_affected())
}

/// The calls of a tenant as the console shows them.
pub struct Activity {
    /// Of the last day: tool, admitted, completed, refused, unknown or pending.
    pub by_tool: Vec<(String, i64, i64, i64, i64)>,
    /// The newest calls.
    pub recent: Vec<Call>,
    /// Operations whose outcome is unknown, or that are past their deadline.
    pub unknown: i64,
}

#[derive(sqlx::FromRow)]
pub struct Call {
    pub invocation_id: String,
    pub tool: String,
    pub uid: String,
    pub form: String,
    #[sqlx(rename = "original_invocation_id")]
    pub original: Option<String>,
    pub admitted_at: DateTime<Utc>,
    pub outcome: Option<String>,
    #[sqlx(rename = "outcome_status")]
    pub status: Option<i32>,
}

pub async fn activity(pool: &PgPool, tenant: &str, limit: i64) -> Result<Activity> {
    let by_tool = sqlx::query_as(
        "SELECT tool, count(*),
                count(*) FILTER (WHERE outcome = 'completed'),
                count(*) FILTER (WHERE outcome IN ('refused', 'conflict', 'withheld')),
                count(*) FILTER (WHERE outcome IS NULL OR outcome = 'unknown')
           FROM mcp_invocations
          WHERE tenant_id = $1 AND admitted_at > now() - interval '1 day'
          GROUP BY tool ORDER BY tool",
    )
    .bind(tenant)
    .fetch_all(pool)
    .await
    .map_err(storage_err)?;
    let recent = sqlx::query_as(
        "SELECT invocation_id, tool, uid, form, original_invocation_id, admitted_at, outcome,
                outcome_status
           FROM mcp_invocations WHERE tenant_id = $1
          ORDER BY admitted_at DESC, invocation_id DESC LIMIT $2",
    )
    .bind(tenant)
    .bind(limit)
    .fetch_all(pool)
    .await
    .map_err(storage_err)?;
    let unknown = sqlx::query_scalar(
        "SELECT count(*) FROM mcp_operations
          WHERE tenant_id = $1
            AND (state = 'unknown' OR (state = 'pending' AND now() > deadline_at))",
    )
    .bind(tenant)
    .fetch_one(pool)
    .await
    .map_err(storage_err)?;
    Ok(Activity {
        by_tool,
        recent,
        unknown,
    })
}

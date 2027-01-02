// SPDX-License-Identifier: Apache-2.0
//! Removal of old records, by one Server at a time and in small batches, and
//! the end of idle sessions.
//!
//! `cleanup_turns` (migration 0162) has one row for each kind of record. A
//! Server that finds it due has the turn until `TURN` has passed without a
//! batch. Times are those of the database.
use sqlx::PgPool;
use std::time::Duration;

/// Much longer than one batch and the pause after it.
pub const TURN: Duration = Duration::from_secs(300);
/// Rows of one statement, so that its locks and its log stay small.
pub const BATCH: u64 = 1000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Records {
    IdempotencyKeys,
    CommandReceipts,
    /// Counted from their expiry. Until then a token needs its record.
    AccessTokens,
    ApplicationOperations,
    ApplicationAudit,
    /// Counted from their expiry. A tombstone keeps the key spent.
    McpOperationKeys,
    /// They expire and stay.
    IdleSessions,
}

impl Records {
    pub const fn table(self) -> &'static str {
        match self {
            Self::IdempotencyKeys => "idempotency_keys",
            Self::CommandReceipts => "command_receipts",
            Self::AccessTokens => "access_tokens",
            Self::ApplicationOperations => "application_operations",
            Self::ApplicationAudit => "application_audit",
            Self::McpOperationKeys => "mcp_operations",
            Self::IdleSessions => "sessions",
        }
    }

    /// What gives the age. An index has it, except for sessions.
    const fn since(self) -> &'static str {
        match self {
            Self::IdempotencyKeys => "created_at",
            Self::CommandReceipts => "completed_at",
            Self::AccessTokens | Self::McpOperationKeys => "expires_at",
            Self::ApplicationOperations | Self::ApplicationAudit => "recorded_at",
            Self::IdleSessions => "COALESCE(last_turn_at, created_at)",
        }
    }

    /// A claim without an outcome stays until an operator has looked at it.
    const fn only(self) -> &'static str {
        match self {
            Self::CommandReceipts => "state = 'completed' AND ",
            Self::IdleSessions => "state = 'open' AND ",
            _ => "",
        }
    }
}

/// The right to do one kind of work, such as to remove one kind of record.
#[derive(Debug)]
pub struct Turn {
    work: &'static str,
    holder: String,
}

/// The turn for these records, if they are due and no other Server has it.
pub async fn take(pool: &PgPool, records: Records) -> sqlx::Result<Option<Turn>> {
    take_work(pool, records.table()).await
}

/// The turn for `work`, if it is due and no other Server has it.
pub async fn take_work(pool: &PgPool, work: &'static str) -> sqlx::Result<Option<Turn>> {
    let turn = Turn {
        work,
        holder: uuid::Uuid::now_v7().to_string(),
    };
    let taken = sqlx::query(
        "INSERT INTO cleanup_turns AS t (records, holder, due_at)
         SELECT $1, $2, now() + make_interval(secs => $3)
          WHERE NOT EXISTS (SELECT FROM cleanup_turns WHERE records = $1 AND due_at > now())
         ON CONFLICT (records) DO UPDATE SET holder = excluded.holder, due_at = excluded.due_at
          WHERE t.due_at <= now()",
    )
    .bind(work)
    .bind(&turn.holder)
    .bind(TURN.as_secs_f64())
    .execute(pool)
    .await?;
    Ok((taken.rows_affected() == 1).then_some(turn))
}

impl Turn {
    /// Keeps the turn for another [`TURN`]. False if another Server has it.
    pub async fn renew(&self, pool: &PgPool) -> sqlx::Result<bool> {
        let renewed = sqlx::query(
            "UPDATE cleanup_turns SET due_at = now() + make_interval(secs => $3)
              WHERE records = $1 AND holder = $2",
        )
        .bind(self.work)
        .bind(&self.holder)
        .bind(TURN.as_secs_f64())
        .execute(pool)
        .await?;
        Ok(renewed.rows_affected() == 1)
    }

    /// Removes up to [`BATCH`] of the records of this turn that are older
    /// than `keep`, and renews the turn.
    /// Idle sessions expire in one statement, because each one reads the whole
    /// table. Changes nothing after the turn has passed to another Server.
    pub async fn remove(
        &self,
        pool: &PgPool,
        records: Records,
        keep: Duration,
    ) -> sqlx::Result<u64> {
        let (table, since, only) = (records.table(), records.since(), records.only());
        let old = format!("{only}{since} < now() - make_interval(secs => $4)");
        let delete = format!(
            "DELETE FROM {table}
              WHERE ctid = ANY (ARRAY (
                        SELECT ctid FROM {table} WHERE {old}
                         ORDER BY {since} LIMIT {BATCH} FOR UPDATE SKIP LOCKED))
                AND EXISTS (SELECT FROM turn)"
        );
        let change = match records {
            Records::McpOperationKeys => format!(
                ", gone AS ({delete} RETURNING tenant_id, uid, tool, key_id, expires_at)
                 INSERT INTO mcp_operation_tombstones (tenant_id, uid, tool, key_id, expires_at)
                 SELECT tenant_id, uid, tool, key_id, expires_at FROM gone
                 ON CONFLICT (tenant_id, uid, tool, key_id) DO NOTHING"
            ),
            Records::IdleSessions => format!(
                "UPDATE sessions SET state = 'expired'
                  WHERE {old} AND EXISTS (SELECT FROM turn)"
            ),
            _ => delete,
        };
        let removed = sqlx::query(&format!(
            "WITH turn AS (
                 UPDATE cleanup_turns SET due_at = now() + make_interval(secs => $3)
                  WHERE records = $1 AND holder = $2 RETURNING records)
             {change}"
        ))
        .bind(self.work)
        .bind(&self.holder)
        .bind(TURN.as_secs_f64())
        .bind(keep.as_secs_f64())
        .execute(pool)
        .await?;
        Ok(removed.rows_affected())
    }

    /// The next pass begins after `pause`, on any Server.
    pub async fn finish(self, pool: &PgPool, pause: Duration) -> sqlx::Result<()> {
        sqlx::query(
            "UPDATE cleanup_turns SET holder = NULL, due_at = now() + make_interval(secs => $3)
              WHERE records = $1 AND holder = $2",
        )
        .bind(self.work)
        .bind(&self.holder)
        .bind(pause.as_secs_f64())
        .execute(pool)
        .await?;
        Ok(())
    }
}
